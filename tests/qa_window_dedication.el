;;; -*- lexical-binding: nil; -*-
;; Issue #83: dedication flags retain their original Lisp identity.
(let* ((window (selected-window))
       (original (window-buffer window))
       (old-flag (window-dedicated-p window))
       (buffer (generate-new-buffer " *qa83-other*")))
  (unwind-protect
      (progn
        (dolist (flag (list nil t 'side 'display 'x 0 1 "weak" '(weak) [weak]))
          (qa (eq (set-window-dedicated-p window flag) flag) t)
          (qa (eq (window-dedicated-p window) flag) t)
          (qa (eq (window-dedicated-p) flag) t)
          ;; Reassigning the existing buffer must preserve dedication.
          (qa (set-window-buffer window original) nil)
          (qa (eq (window-dedicated-p window) flag) t)
          (let ((configuration (current-window-configuration)))
            (set-window-dedicated-p window nil)
            (set-window-configuration configuration)
            (qa (eq (window-dedicated-p window) flag) t))
          (let ((state (window-state-get window)))
            (qa (eq (cdr (assq 'dedicated (cddr (assq 'buffer state)))) flag) t)
            (set-window-dedicated-p window nil)
            (window-state-put state window)
            (qa (equal (window-dedicated-p window) flag) t))
          (if (eq flag t)
              (progn
                (qa-err (set-window-buffer window buffer) 'error)
                (qa (eq (window-buffer window) original) t)
                (qa (window-dedicated-p window) t))
            (qa (set-window-buffer window buffer) nil)
            (qa (window-dedicated-p window) nil)
            (set-window-buffer window original)))
        (dolist (flag (list nil t 'side 'display '(weak) [weak]))
          (set-window-dedicated-p window nil)
          (window--display-buffer original window 'window (list (cons 'dedicated flag)))
          (qa (eq (window-dedicated-p window) flag) t)
          (set-window-dedicated-p window nil)
          (let ((display-buffer-mark-dedicated flag))
            (window--display-buffer original window 'window nil)
            (qa (eq (window-dedicated-p window) flag) t)))
      (set-window-dedicated-p window nil)
      (let ((display-buffer-mark-dedicated nil))
        (window--display-buffer original window 'window
                                (list (cons (make-symbol "dedicated") t)))
        (qa (window-dedicated-p window) nil))
      (set-window-dedicated-p window nil)
      (let ((display-buffer-mark-dedicated nil))
        (window--display-buffer original window (make-symbol "reuse")
                                '((dedicated . t)))
        (qa (window-dedicated-p window) t))
      (let ((old-bump (symbol-function 'window-bump-use-time))
            (calls 0))
        (unwind-protect
            (progn
              (fset 'window-bump-use-time
                    (lambda (_window) (setq calls (1+ calls))))
              (window--display-buffer
               original window 'window
               (list (cons (make-symbol "bump-use-time") t)))
              (qa calls 0))
          (fset 'window-bump-use-time old-bump)))
      (let ((option 'bump-use-time)
            (old-bump (symbol-function 'window-bump-use-time))
            (calls 0))
        (unwind-protect
            (progn
              (fset 'window-bump-use-time
                    (lambda (_window) (setq calls (1+ calls))))
              (unintern option obarray)
              (window--display-buffer
               original window 'window (list (cons option t)))
              (qa calls 1))
          (fset 'window-bump-use-time old-bump)))
        (qa-err-data (set-window-dedicated-p 5 'x) 'wrong-type-argument '(window-live-p 5))
        (qa-err-data (window-dedicated-p 5) 'wrong-type-argument '(window-live-p 5)))
    (set-window-dedicated-p window nil)
    (set-window-buffer window original)
    (set-window-dedicated-p window old-flag)
    (kill-buffer buffer)))
;; The minibuffer is a live window and participates in configurations too.
(let* ((window (minibuffer-window)) (old (window-dedicated-p window)))
  (unwind-protect
      (dolist (flag (list nil t 'side '(weak)))
        (set-window-dedicated-p window flag)
        (let ((configuration (current-window-configuration)))
          (set-window-dedicated-p window nil)
          (set-window-configuration configuration)
          (qa (eq (window-dedicated-p window) flag) t)))
    (set-window-dedicated-p window old)))

;; The `reuse' display-buffer type remains the canonical marker after unintern.
(qa (let* ((reuse 'reuse)
           (window (selected-window))
           (old (window-dedicated-p window)))
      (unwind-protect
          (progn
            (set-window-dedicated-p window nil)
            (unintern reuse obarray)
            (window--display-buffer
             (window-buffer window) window reuse '((dedicated . t)))
            (window-dedicated-p window))
        (set-window-dedicated-p window old)))
    nil)

;; The C-backed default dedication flag remains visible after unintern.
(qa (let* ((option 'display-buffer-mark-dedicated)
           (window (selected-window))
           (old (window-dedicated-p window)))
      (unwind-protect
          (let ((display-buffer-mark-dedicated t))
            (set-window-dedicated-p window nil)
            (unintern option obarray)
            (window--display-buffer (window-buffer window) window 'window nil)
            (window-dedicated-p window))
        (set-window-dedicated-p window old)))
    t)

;; The original action-alist key remains recognized after unintern.
(qa (let* ((key 'dedicated)
           (window (selected-window))
           (old (window-dedicated-p window))
           (flag 'qa-dedicated-unintern-flag))
      (unwind-protect
          (progn
            (set-window-dedicated-p window nil)
            (unintern key obarray)
            (window--display-buffer
             (window-buffer window) window 'window (list (cons key flag)))
            (eq (window-dedicated-p window) flag))
        (set-window-dedicated-p window old)))
    t)

;; GNU prepares the destination even when reading STATE subsequently fails.
(qa (save-window-excursion
      (delete-other-windows)
      (let* ((old (selected-window))
             (side (split-window-right)))
        (set-window-parameter side 'window-side 'right)
        (list (condition-case err (window-state-put "bad")
                (error (car err)))
              (length (window-list)) (window-live-p old) (window-live-p side))))
    '(wrong-type-argument 1 nil nil))

(qa (save-window-excursion
      (delete-other-windows)
      (let* ((old (selected-window))
             (state (window-state-get old))
             (outside (split-window-right))
             (inside (split-window-below)))
        (window-state-put state (window-parent inside))
        (list (window-live-p old) (window-live-p inside)
              (window-live-p outside) (length (window-list)))))
    '(nil nil t 2))

(princ (qa--done))
