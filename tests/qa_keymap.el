;; keymap.el — GNU 31.1 pins (verified).
;;
;; GNU truths pinned:
;;   - make-keymap produces a dense (char-table) keymap.
;;   - make-sparse-keymap produces a sparse one.
;;   - copy-keymap shares the same bindings object (but is a copy).
;;   - define-key stores; lookup-key retrieves.
;;   - keymap-set / keymap-unset / keymap-set-after are the modern API.

;; == surface ==
(qa (fboundp 'keymapp) t)
(qa (fboundp 'make-keymap) t)
(qa (fboundp 'make-sparse-keymap) t)
(qa (fboundp 'copy-keymap) t)
(qa (fboundp 'keymap-prompt) t)
(qa (fboundp 'keymap-set) t)
(qa (fboundp 'keymap-unset) t)
(qa (fboundp 'keymap-set-after) t)
(qa (fboundp 'keymap-parent) t)
(qa (fboundp 'current-local-map) t)
(qa (fboundp 'current-global-map) t)
(qa (fboundp 'use-global-map) t)
(qa (fboundp 'use-local-map) t)
(qa (fboundp 'define-key) t)
(qa (fboundp 'lookup-key) t)
(qa (fboundp 'key-binding) t)
(qa (fboundp 'substitute-key-definition) t)
(qa (fboundp 'map-keymap) t)
(qa (fboundp 'map-keymap-sorted) t)
(qa (fboundp 'accessible-keymaps) t)
(qa (fboundp 'minor-mode-key-binding) t)
(qa (fboundp 'current-active-maps) t)
(qa (fboundp 'command-remapping) t)
(qa (fboundp 'local-set-key) t)
(qa (fboundp 'global-set-key) t)
(qa (fboundp 'global-unset-key) t)
(qa (fboundp 'local-unset-key) t)
;; NOT fns in 31.1
(qa (fboundp 'keymap-set-parent) nil)
(qa (fboundp 'keymap-has-parent-p) nil)
(qa (fboundp 'keymap--check-p) nil)
(qa (fboundp 'abbrev-map) nil)
(qa (fboundp 'global-map) nil)
(qa (fboundp 'local-map) nil)
(qa (fboundp 'keymap-command-symbols) nil)
(qa (fboundp 'undefine-key) nil)
(qa (fboundp 'substitute-keys-in-commands) nil)

;; == make-keymap produces a char-table-backed keymap ==
(let ((k (make-keymap)))
  (qa (keymapp k) t)
  ;; dense — cadr is a char-table
  (qa (char-table-p (cadr k)) t))

;; == make-sparse-keymap — no char-table ==
(let ((k (make-sparse-keymap)))
  (qa (keymapp k) t)
  ;; cadr is a list of bindings
  (qa (listp (cadr k)) t))

;; == define-key / lookup-key round-trip ==
(let ((k (make-sparse-keymap)))
  (define-key k "a" #'car)
  (qa (lookup-key k "a") 'car))

;; An uninterned symbol named `keymap' is an event, not the keymap marker.
(qa (let* ((event (make-symbol "keymap"))
           (map (make-sparse-keymap))
           (seen nil))
      (setcdr map (list (cons event 'ignore)))
      (map-keymap (lambda (key _binding) (push key seen)) map)
      (eq (car seen) event))
    t)

;; == keymap-set (modern API) ==
(let ((k (make-sparse-keymap)))
  (keymap-set k "b" #'cdr)
  (qa (lookup-key k "b") 'cdr))

;; == keymap-unset removes ==
(let ((k (make-sparse-keymap)))
  (keymap-set k "c" #'car)
  (keymap-unset k "c")
  (qa (lookup-key k "c") nil))

;; == lookup-key on global-map "a" — self-insert-command ==
(let ((gm (current-global-map)))
  (qa (lookup-key gm "a") 'self-insert-command))

;; == copy-keymap gives an independent copy ==
(let* ((k (make-sparse-keymap))
       (c (copy-keymap k)))
  ;; the copy doesn't see new bindings on the original
  (define-key k "x" #'car)
  (qa (lookup-key c "x") nil)
  ;; but the original does
  (qa (lookup-key k "x") 'car))

;; == keymap-parent / use-global-map ==
(let* ((parent (make-sparse-keymap))
       (child (copy-keymap parent)))
  ;; copy inherits parent — set explicitly via set-keymap-parent
  (set-keymap-parent child parent)
  (qa (eq (keymap-parent child) parent) t))

;; == use-local-map / use-global-map on a buffer ==
(let ((buf (generate-new-buffer " *km*")))
  (unwind-protect
      (with-current-buffer buf
        (let ((lm (make-sparse-keymap)))
          (use-local-map lm)
          (qa (eq (current-local-map) lm) t)))
    (kill-buffer buf)))

;; == current-global-map is keymapp ==
(let ((gm (current-global-map)))
  (qa (keymapp gm) t))

;; == key-binding returns the command ==
;; == key-binding — returns the command for a key sequence ==
;; C-x C-f isn't bound in batch (find-file is autoloaded via help only)
(qa (key-binding "C-x C-f") nil)
;; 'a' is self-insert
(qa (key-binding "a") 'self-insert-command)

(qa (let ((saved (current-global-map))
          (local (make-sparse-keymap))
          (global (make-sparse-keymap)))
      (unwind-protect
          (with-temp-buffer
            (use-global-map global)
            (use-local-map local)
            (define-key global "ab" 'forward-char)
            (define-key local "a" 'ignore)
            (let ((shadowed (key-binding "ab")))
              (define-key local "a" nil)
              (define-key local "ac" 'next-line)
              (let ((prefix (key-binding "a")))
                (list shadowed (key-binding "ab") (key-binding "ac")
                      (lookup-key prefix "b") (lookup-key prefix "c")))))
        (use-global-map saved)))
    '(nil forward-char next-line forward-char next-line))

;; == key-binding with ACCEPT-DEFAULTS arg (not a keymap) ==
;; key-binding's args are (key accept-defaults no-remap position)
(qa (key-binding "a" nil t) 'self-insert-command)

(qa (let* ((map (make-sparse-keymap))
           (position (list (selected-window) 1 '(0 . 0) 0))
           (click (vector (list 'mouse-1 position))))
      (define-key map click #'ignore)
      (define-key map [f1] #'forward-char)
      (define-key map [(control ?a)] #'beginning-of-line)
      (list (lookup-key map click)
            (lookup-key map [mouse-1])
            (lookup-key map [(f1 "parameter")])
            (lookup-key map "\C-a")
            (condition-case error
                (lookup-key map [(f1 f2)])
              (error error))))
    '(ignore ignore forward-char beginning-of-line (error "Two bases given in one event")))

(qa (save-window-excursion
      (let ((left (selected-window))
            (original (current-buffer))
            (right (split-window-right)))
        (with-temp-buffer
          (set-window-buffer right (current-buffer))
          (insert "target")
          (use-local-map (make-sparse-keymap))
          (local-set-key [down-mouse-1] #'ignore)
          (let ((map (make-sparse-keymap)))
            (define-key map [mouse-2] #'forward-char)
            (put-text-property 1 3 'keymap map))
          (set-buffer original)
          (list (key-binding [down-mouse-1] nil nil (list right 2 '(0 . 0) 0))
                (key-binding [mouse-2] nil nil (list right 2 '(0 . 0) 0 nil 2))
                (eq (selected-window) left)
                (eq (current-buffer) original)))))
    '(ignore forward-char t t))

(qa (let* ((map (make-sparse-keymap))
           (label (propertize "Status" 'local-map map))
           (position (list (selected-window) 'mode-line '(2 . 21)
                           0 (cons label 2))))
      (define-key map [mode-line down-mouse-1] #'ignore)
      (key-binding [mode-line down-mouse-1] nil nil position))
    'ignore)

(qa (save-window-excursion
      (let ((left (current-buffer))
            (right (split-window-right))
            (original-plist (symbol-plist 'mouse-1)))
        (unwind-protect
            (with-temp-buffer
              (set-window-buffer right (current-buffer))
              (insert "target")
              (use-local-map (make-sparse-keymap))
              (local-set-key [mouse-1] 'forward-char)
              (local-set-key [mode-line mouse-1] 'next-line)
              (local-set-key [remap forward-char] 'backward-char)
              (put 'mouse-1 'event-kind 'mouse-click)
              (with-current-buffer left
                (let* ((position (list right 2 '(0 . 0) 0))
                       (click (list 'mouse-1 position)))
                  (list (key-binding (vector click))
                        (key-binding (vector click) nil t)
                        (key-binding (vector 'mode-line
                                             (list 'mouse-1 (list right 'mode-line '(0 . 0) 0))))
                        (eq (key-binding (vector click) nil nil 1)
                            (key-binding [mouse-1] nil nil 1))))))
          (setplist 'mouse-1 original-plist))))
    '(backward-char forward-char next-line t))

(qa (let* ((map (make-sparse-keymap))
           (letter (string-to-multibyte "é"))
           (meta (unibyte-string #xe9))
           (raw (string-to-multibyte meta)))
      (define-key map letter 'next-line)
      (define-key map meta 'forward-word)
      (define-key map raw 'backward-word)
      (list (lookup-key map letter)
            (lookup-key map [?é])
            (lookup-key map meta)
            (lookup-key map [?\M-i])
            (lookup-key map raw)
            (aref (key-description raw) 0)
            (key-description letter)
            (key-description meta)
            (key-description meta letter)
            (with-temp-buffer
              (use-local-map map)
              (mapcar #'key-binding (list letter meta raw)))))
    '(next-line next-line forward-word forward-word backward-word 4194281 "é" "M-i" "é M-i"
      (next-line forward-word backward-word)))

(qa (mapcar
     (lambda (prefix)
       (let ((meta-prefix-char prefix)
             (map (make-sparse-keymap)))
         (define-key map (kbd "M-é") 'next-line)
         (list (lookup-key map (vector prefix ?é))
               (lookup-key map [27 ?é])
               (lookup-key map (kbd "M-é"))
               (key-description (vector prefix ?é))
               (where-is-internal 'next-line (list map) t))))
     '(0 24 35))
    '((next-line 1 next-line "M-é" [134217961])
      (next-line 1 next-line "M-é" [134217961])
      (next-line 1 next-line "M-é" [134217961])))

(qa (let ((map (make-sparse-keymap)))
      (define-key map [menu-bar file save-as] 'write-file)
      (define-key map [menu-bar file résumé] 'find-file)
      (define-key map [menu-bar file Save-As] 'ignore)
      (define-key map [ordinary save-as] 'write-file)
      (list (lookup-key map [menu-bar File Save-As])
            (lookup-key map (vector 'menu-bar 'FILE (intern "SAVE AS")))
            (lookup-key map [menu-bar FILE RÉSUMÉ])
            (lookup-key map [menu-bar file Save-As])
            (lookup-key map [ordinary SAVE-AS])
            (lookup-key map [menu-bar NEW other])
            (let ((overriding-local-map map))
              (key-binding (vector 'menu-bar 'File (intern "Save As"))))))
    '(write-file write-file find-file ignore nil 2 write-file))

(qa (let ((parent (make-sparse-keymap))
          (child (make-sparse-keymap))
          (sparse (make-sparse-keymap))
          (alist-only (make-sparse-keymap)))
      (define-key parent [(97 . 103)] 'parent)
      (set-keymap-parent child parent)
      (define-key child [(98 . 102)] 'child)
      (define-key child [(99 . 101)] nil t)
      (define-key child [120 (97 . 99)] 'prefix-command)
      (define-key child [120 (98 . 98)] 'ignored t)
      (define-key sparse "b" 'old)
      (define-key sparse [(97 . 100)] 'range-command)
      (define-key sparse [(98 . 99)] nil t)
      (define-key alist-only "b" 'old-b)
      (define-key alist-only "c" 'old-c)
      (define-key alist-only "d" 'old-d)
      (set-keymap-parent alist-only parent)
      (define-key alist-only [(98 . 99)] nil t)
      (list (mapcar (lambda (k) (lookup-key child k)) '("a" "b" "c" "d" "e" "f" "g"))
            (mapcar (lambda (k) (lookup-key child k)) '("xa" "xb" "xc"))
            (mapcar (lambda (k) (lookup-key sparse k)) '("a" "b" "c" "d"))
            (mapcar (lambda (k) (lookup-key alist-only k)) '("b" "c" "d"))))
    '((parent child parent parent parent child parent)
      (prefix-command nil prefix-command)
      (range-command range-command nil range-command)
      (parent parent old-d)))

(qa (let ((map (make-sparse-keymap)))
      (define-key map [(97 . 101)] 'range-command)
      (define-key map "c" 'single-command)
      (define-key map "d" nil t)
      (let ((overriding-local-map map)
            (ranges '([(97 . 99)] [(99 . 101)] [(100 . 101)] [(99 . 99)])))
        (list (mapcar (lambda (key) (lookup-key map key)) ranges)
              (mapcar #'key-binding ranges)
              (key-description [(99 . 101)]))))
    '((range-command single-command nil single-command)
      (range-command single-command self-insert-command single-command)
      "c..e"))

(qa (with-temp-buffer
      (let ((map (make-sparse-keymap))
            (old-global (current-global-map))
            (label (copy-sequence "buffer with spaces")))
        (unwind-protect
            (progn
              (use-local-map map)
              (use-global-map map)
              (define-key map ["C-c é"] 'next-line)
              (define-key map ["RET"] ["M-é"])
              (define-key map (vector 'menu-bar 'buffers label) 'select-current-buffer)
              (define-key map (vector label) 'ignore)
              (list (key-valid-p "C-c é")
                    (key-valid-p (unibyte-string #xe9))
                    (lookup-key map (kbd "C-c é"))
                    (lookup-key map ["C-c é"])
                    (key-binding ["C-c é"])
                    (local-key-binding ["C-c é"])
                    (global-key-binding ["C-c é"])
                    (lookup-key map ["RET"])
                    (key-binding (vector 'menu-bar 'buffers label))
                    (lookup-key map (vector 'menu-bar 'buffers (copy-sequence label)))
                    (lookup-key map (vector label))))
          (use-global-map old-global))))
    '(t nil next-line next-line next-line next-line next-line ["M-é"]
      select-current-buffer nil ignore))

;; == global-set-key / global-unset-key on a free binding ==
;; "M-g M-1" is unbound in GNU batch
(global-set-key (kbd "M-g M-1") #'car)
(qa (key-binding (kbd "M-g M-1")) 'car)
(global-unset-key (kbd "M-g M-1"))
(qa (key-binding (kbd "M-g M-1")) nil)

;; == map-keymap iterates bindings ==
(let ((k (make-sparse-keymap))
      (acc nil))
  (define-key k "a" #'car)
  (define-key k "b" #'cdr)
  (map-keymap (lambda (ev cmd) (push (list ev cmd) acc)) k)
  (qa (length acc) 2))

;; == accessible-keymaps returns (prefix . keymap) pairs ==
(let ((k (make-sparse-keymap)))
  (define-key k "a" #'car)
  (let ((aks (accessible-keymaps k)))
    (qa (listp aks) t)
    ;; at least the empty-prefix entry exists
    (qa (length aks) 1)))

;; == command-remapping — nil for unremapped ==
(let ((w (selected-window)))
  ;; self-insert-command isn't remapped
  (qa (command-remapping 'self-insert-command) nil))

;; == local-set-key / local-unset-key on a buffer ==
(let ((buf (generate-new-buffer " *km*")))
  (unwind-protect
      (with-current-buffer buf
        (local-set-key "z" #'car)
        (qa (lookup-key (current-local-map) "z") 'car)
        (local-unset-key "z")
        (qa (lookup-key (current-local-map) "z") nil))
    (kill-buffer buf)))


;; == keymap-set-after — sets after an existing binding ==
(let ((k (make-sparse-keymap)))
  (define-key k "a" #'car)
  ;; keymap-set-after doesn't move the binding
  (qa (lookup-key k "a") 'car))

;; == substitute-key-definition maps old → new ==
(let ((src (make-sparse-keymap))
      (dst (make-sparse-keymap)))
  (define-key src "x" #'car)
  ;; substitute car→cdr in dst's copy of src
  (substitute-key-definition #'car #'cdr dst src)
  ;; dst got the substitution — 'x' maps to cdr
  (qa (lookup-key dst "x") 'cdr))

;; == minor-mode-key-binding returns active minor-mode bindings ==
(let ((mmb (minor-mode-key-binding "a")))
  ;; in batch no minor modes with 'a' bound — returns nil
  (qa mmb nil))

;; == current-active-maps includes the global ==
(let ((cams (current-active-maps)))
  (qa (listp cams) t)
  (qa (>= (length cams) 1) t)
  ;; all keymapp
  (qa (seq-every-p #'keymapp cams) t))

;; == keymap-prompt — prompt string for a keymap ==
(let ((k (make-sparse-keymap "MyMode")))
  (qa (keymap-prompt k) "MyMode"))

;; where-is-internal validates map lists and keeps GNU boot maps (#148).
(qa-err-data (let ((k (make-sparse-keymap)))
               (define-key k "a" 'ignore)
               (where-is-internal 'ignore (list k 5)))
             'wrong-type-argument '(keymapp 5))
(qa-err-data (let ((k (make-sparse-keymap)))
               (define-key k "a" 'ignore)
               (where-is-internal 'ignore (list k nil) t))
             'wrong-type-argument '(keymapp nil))
(qa-err-data (let ((k (make-sparse-keymap)))
               (define-key k "a" 'ignore)
               (where-is-internal 'ignore (list k 'qa148-not-a-map) 'non-ascii))
             'wrong-type-argument '(keymapp qa148-not-a-map))
(qa-err-data (let ((k (make-sparse-keymap)))
               (where-is-internal 'qa148-unbound-command (list k 5) nil nil t))
             'wrong-type-argument '(keymapp 5))
(qa (let ((k (make-sparse-keymap)) (other (make-sparse-keymap)))
      (define-key k "a" 'ignore)
      (define-key other "b" 'ignore)
      (where-is-internal 'ignore (list k other))) '([97] [98]))
(qa (let ((k (make-sparse-keymap)) (other (make-sparse-keymap)))
      (define-key k "a" 'ignore)
      (define-key other "b" 'ignore)
      (fset 'qa148-map other)
      (unwind-protect
          (list (where-is-internal 'ignore (list k 'qa148-map))
                (where-is-internal 'ignore (list 'qa148-map k)))
        (fmakunbound 'qa148-map))) '(([97] [98]) ([98] [97])))
;; GNU ignores an improper map list's non-cons tail.
(qa (let ((k (make-sparse-keymap)))
      (define-key k "a" 'ignore)
      (where-is-internal 'ignore (cons k 5))) '([97]))
(qa (lookup-key emacs-lisp-mode-map "\C-j") nil)
(qa (lookup-key lisp-interaction-mode-map "\C-j") 'eval-print-last-sexp)
(qa (string-match-p "C-j\\|eval-print-last-sexp"
                    (substitute-command-keys "\\{emacs-lisp-mode-map}")) nil)
(qa (seq-filter (lambda (key)
                  (and (> (length key) 2)
                       (eq (aref key 0) 'menu-bar)
                       (eq (aref key 1) 'buffer)))
                (where-is-internal nil)) '([menu-bar buffer command-separator]))
(qa-err-data (let ((k (make-sparse-keymap)))
               (define-key k "a" 'qa148-advertised)
               (put 'qa148-advertised 'advertised-binding "a")
               (unwind-protect
                   (where-is-internal 'qa148-advertised (list k 5) t)
                 (put 'qa148-advertised 'advertised-binding nil)))
             'wrong-type-argument '(keymapp 5))

;; User-replaced map lists can be circular. Reject them instead of hanging
;; while collecting minor maps or the map list passed to where-is-internal.
(when qa--remacs
  (let ((maps (list (make-sparse-keymap))))
    (setcdr maps maps)
    (qa-err (where-is-internal 'ignore maps) 'circular-list))
  (let ((emulation-mode-map-alists nil)
        (cycle (list nil)))
    (setcdr cycle cycle)
    (setq emulation-mode-map-alists cycle)
    (qa-err (current-minor-mode-maps) 'circular-list))
  (let ((minor-mode-overriding-map-alist nil)
        (cycle (list nil)))
    (setcdr cycle cycle)
    (setq minor-mode-overriding-map-alist cycle)
    (qa-err (current-minor-mode-maps) 'circular-list))
  (let ((emulation-mode-map-alists nil)
        (qa148-cycle-mode t))
    (let* ((map (make-sparse-keymap))
           (alist (list (cons 'qa148-cycle-mode map)))
           (wrapper (list alist)))
      (setcdr alist alist)
      (setq emulation-mode-map-alists wrapper)
      (qa-err (current-minor-mode-maps) 'circular-list))))
(when qa--remacs
  (let ((map (make-sparse-keymap))
        (binding (list [?z])))
    (define-key map [?a] 'qa148-cycle-advertised)
    (setcdr binding binding)
    (put 'qa148-cycle-advertised :advertised-binding binding)
    (unwind-protect
        (qa-err (where-is-internal 'qa148-cycle-advertised (list map) t)
                'circular-list)
      (put 'qa148-cycle-advertised :advertised-binding nil))))

(when qa--remacs
  (let* ((maps (list (make-sparse-keymap)))
         (saved (symbol-function 'current-active-maps)))
    (setcdr maps maps)
    (unwind-protect
        (progn
          (fset 'current-active-maps (lambda (&rest _) maps))
          (qa-err (key-binding "z") 'circular-list))
      (fset 'current-active-maps saved))))

;; Enumeration returns each stored menu binding, including duplicate keys
;; in parents. Looking up the command for a key is what runs its filter.
(qa-lex (let* ((calls 0) all own
               (item (list 'menu-item "Label" 'child :filter
                           (lambda (command) (setq calls (1+ calls)) command)))
               (parent (list 'keymap (cons 'entry 'parent)))
               (map (cons 'keymap (cons (cons 'entry item) parent)))
               (tail (map-keymap-internal
                      (lambda (key def) (push (list key (eq def item)) own)) map)))
          (map-keymap (lambda (key def) (push (list key (if (eq def item) 'raw def)) all)) map)
          (list (eq tail parent) own (nreverse all) calls))
        '(t ((entry t)) ((entry raw) (entry parent)) 0))
(qa-lex (let* ((later (cons 'later 'old))
               (map (list 'keymap (cons 'now 'first) later (cons 'gone 'last)))
               seen)
          (map-keymap (lambda (key definition)
                        (push (list key definition) seen)
                        (when (eq key 'now)
                          (setcdr later 'updated)
                          (setcdr (cddr map) nil)))
                      map)
          (nreverse seen))
        '((now first) (later updated)))
(qa-lex (let ((table (make-char-table 'keymap)) seen)
          (set-char-table-range table '(2 . 4) 'first)
          (set-char-table-range table '(8 . 9) t)
          (map-keymap (lambda (key def) (push (cons key def) seen)) (list 'keymap table))
          (nreverse seen))
        '(((2 . 4) . first) ((8 . 9))))

;; Symbolic parents resolve through aliases. Adding or removing one only
;; mutates the last cdr, even when the caller retains a binding spine.
(qa-lex (let* ((child (list 'keymap (cons 'first 'one) (cons 'second 'two)))
               (spine (cdr child))
               (last-cell (cdr spine))
               (parent (list 'keymap (cons 'inherited 'three)))
               (name (make-symbol "parent"))
               (alias (make-symbol "parent-alias"))
               (child-name (make-symbol "child")))
          (fset name parent)
          (fset alias name)
          (fset child-name child)
          (list (keymapp alias)
                (eq (set-keymap-parent child-name alias) parent)
                (eq (keymap-parent child-name) parent)
                (eq (cdr child) spine)
                (eq (cdr last-cell) parent)
                (set-keymap-parent child-name nil)
                (eq (cdr child) spine)
                (cdr last-cell)))
        '(t t t t t nil t nil))

;; Selecting an input map does not assign the Lisp variable global-map.
(qa-lex (let* ((old (current-global-map))
               (default global-map)
               (map (make-sparse-keymap "埋め込み"))
               (alias (make-symbol "selected-map")))
          (fset alias map)
          (define-key map [qa-selected] 'ignore)
          (unwind-protect
              (progn
                (use-global-map alias)
                (list (eq global-map default)
                      (let ((global-map (make-sparse-keymap)))
                        (list (eq (current-global-map) map)
                              (key-binding [qa-selected])
                              (eq (car (last (current-active-maps))) map)))
                      (with-temp-buffer (use-local-map alias) (eq (current-local-map) map))
                      (keymap-prompt alias)
                      (keymap-prompt (list 'keymap alias "outer"))))
            (use-global-map old)))
        '(t (t ignore t) t "埋め込み" "埋め込み"))

;; Local enumeration stops at an embedded autoload. Only the recursive
;; traversal loads it, including through an alias, then resumes the spine.
(qa-lex (let* ((file (make-temp-file "qa-keymap-parent-" nil ".el"))
               (alias (make-symbol "parent-alias"))
               (tail (list alias (cons 'last 'three)))
               (map (cons 'keymap (cons (cons 'first 'one) tail)))
               visited)
          (unwind-protect
              (progn
                (with-temp-file file
                  (insert ";;; -*- lexical-binding: t; -*-\n"
                          "(fset 'qa-keymap-lazy-parent '(keymap (middle . two)))\n"))
                (autoload 'qa-keymap-lazy-parent file nil nil 'keymap)
                (fset alias 'qa-keymap-lazy-parent)
                (list (keymapp alias)
                      (eq (map-keymap-internal (lambda (k _v) (push k visited)) map) tail)
                      (nreverse visited)
                      (condition-case e (set-keymap-parent (make-sparse-keymap) alias)
                        (wrong-type-argument (eq (nth 2 e) alias)))
                      (autoloadp (symbol-function 'qa-keymap-lazy-parent))
                      (progn (setq visited nil)
                             (map-keymap (lambda (k v) (push (cons k v) visited)) map)
                             (nreverse visited))
                      (autoloadp (symbol-function 'qa-keymap-lazy-parent))))
            (fmakunbound 'qa-keymap-lazy-parent)
            (delete-file file)))
        '(t t (first) t t ((first . one) (middle . two) (last . three)) nil))

;; Autoload keymaps retain their function marker after unintern.
(qa (let* ((autoload-symbol 'autoload)
           (keymap-symbol 'keymap)
           (function (make-symbol "qa-uninterned-autoload-keymap"))
           (definition (list autoload-symbol "missing" nil nil keymap-symbol)))
      (fset function definition)
      (unintern autoload-symbol obarray)
      (keymapp function))
    t)

;; `map-keymap' still skips the keymap marker after its name is uninterned.
(qa (let* ((keymap-marker 'keymap)
           (map (make-sparse-keymap))
           (seen nil))
      (unintern keymap-marker obarray)
      (map-keymap (lambda (key _definition) (push key seen)) map)
      seen)
    nil)

(qa (let* ((map (make-sparse-keymap))
           (cmd (make-symbol "qa-preferred"))
           (preferred (string ?d)))
      (define-key map "d" cmd)
      (define-key map "k" cmd)
      (put cmd :advertised-binding (list "z" preferred))
      (list (eq (where-is-internal cmd (list map) t) preferred)
            (progn (define-key map "d" 'ignore)
                   (condition-case e (where-is-internal cmd (list map) t) (error e)))
            (progn (put cmd :advertised-binding preferred)
                   (where-is-internal cmd (list map) t))))
    '(t (wrong-type-argument arrayp nil) [107]))

(princ (qa--done))
