;; window.el — GNU 31.1 pins (verified).
;;
;; GNU truths pinned:
;;   - selected-window is always live.
;;   - window-buffer returns a buffer.
;;   - window-minibuffer-p nil for normal windows.
;;   - window-parameter defaults nil.

;; Boundary behavior in batch uses logical lines.
(qa
 (with-temp-buffer
   (save-window-excursion
     (let ((scroll-error-top-bottom nil))
       (set-window-buffer nil (current-buffer))
       (dotimes (_ 28) (insert "line\n"))
       (goto-char 1)
       (scroll-up 0)
       (scroll-down 0)
       (let ((initial (list (point) (window-start))))
         (scroll-up 20)
         (let ((edge (condition-case err (scroll-up) (end-of-buffer (car err))))
               (before-backward (window-start)))
           (scroll-down 50)
           (list initial edge before-backward (point) (window-start)))))))
 '((1 1) end-of-buffer 101 101 1))

(qa
 (with-temp-buffer
   (save-window-excursion
     (let ((goal-column 4)
           (line-move-visual nil)
           (scroll-error-top-bottom nil))
       (set-window-buffer nil (current-buffer))
       (dotimes (_ 100) (insert "abcdefghij\n"))
       (goto-char 1)
       (scroll-up 5)
       (let ((primitive-column (current-column)))
         (scroll-up-command 5)
         (let ((command-column (current-column)))
           (goto-char 2)
           (set-window-start nil 1)
           (let ((edge (condition-case err (scroll-down-command 1)
                         (beginning-of-buffer (car err)))))
             (list primitive-column command-column edge (current-column))))))))
 '(0 4 beginning-of-buffer 1))

(qa (mapcar (lambda (command) (get command 'scroll-command))
            '(scroll-up scroll-down scroll-up-command scroll-down-command
              scroll-up-line scroll-down-line scroll-other-window))
    '(t t t t t t nil))

(qa
 (with-temp-buffer
   (save-window-excursion
     (set-window-buffer nil (current-buffer))
     (dotimes (_ 200) (insert "line\n"))
     (let ((starts
             (mapcar (lambda (context)
                       (goto-char 1)
                       (set-window-start nil 1)
                       (let ((next-screen-context-lines context))
                         (scroll-up))
                       (window-start))
                     '(-10 0 2 1000001))))
       (list (= (nth 0 starts) (nth 1 starts))
             (= (- (nth 1 starts) (nth 2 starts)) 10)
             (nth 3 starts)))))
 '(t t 6))

;; == surface — predicates ==
(qa (fboundp 'windowp) t)
(qa (fboundp 'window-live-p) t)
(qa (fboundp 'window-minibuffer-p) t)
(qa (fboundp 'window-buffer) t)
(qa (fboundp 'window-frame) t)
(qa (fboundp 'window-height) t)
(qa (fboundp 'window-width) t)
(qa (fboundp 'window-total-height) t)
(qa (fboundp 'window-total-width) t)
(qa (fboundp 'window-body-height) t)
(qa (fboundp 'window-body-width) t)
(qa (fboundp 'window-pixel-height) t)
(qa (fboundp 'window-pixel-width) t)
(qa (fboundp 'window-left) t)
(qa (fboundp 'window-right) t)
(qa (fboundp 'window-start) t)
(qa (fboundp 'window-end) t)
(qa (fboundp 'window-point) t)
(qa (fboundp 'window-hscroll) t)
(qa (fboundp 'window-vscroll) t)
(qa (fboundp 'window-scroll-bars) t)
(qa (fboundp 'window-fringes) t)
(qa (fboundp 'window-margins) t)
(qa (fboundp 'window-parameter) t)
(qa (fboundp 'window-parameters) t)
(qa (fboundp 'window-use-time) t)
(qa (fboundp 'window-old-point) t)
(qa (fboundp 'window-min-size) t)
(qa (fboundp 'window-next-sibling) t)
(qa (fboundp 'window-prev-sibling) t)
;; window-minibuffer isn't a fn — the real name is minibuffer-window
(qa (fboundp 'window-minibuffer) nil)
(qa (fboundp 'minibuffer-window) t)
(qa (fboundp 'window-child) t)
(qa (fboundp 'window-left-child) t)
(qa (fboundp 'window-top-child) t)
(qa (fboundp 'window-min-size) t)
(qa (fboundp 'window-list) t)
;; NOT fns in 31.1
(qa (fboundp 'window-selected-p) nil)
(qa (fboundp 'window-top) nil)
(qa (fboundp 'window-bottom) nil)
(qa (fboundp 'window-divider-widths) nil)
(qa (fboundp 'window-set-parameter) nil)
(qa (fboundp 'window-delete) nil)
(qa (fboundp 'window-redisplay-end-trigger) nil)

;; == selected-window basics ==
(let ((w (selected-window)))
  (qa (windowp w) t)
  (qa (window-live-p w) t)
  (qa (window-minibuffer-p w) nil)
  (qa (bufferp (window-buffer w)) t)
  ;; frame
  (qa (framep (window-frame w)) t)
  ;; parameters
  (qa (window-parameters w) nil)
  ;; parameter lookup
  (qa (window-parameter w 'nonexistent) nil))

;; == window-list — in batch there's 1 window ==
(let ((wl (window-list)))
  (qa (listp wl) t)
  (qa (>= (length wl) 1) t)
  ;; every entry is a window
  (qa (seq-every-p #'windowp wl) t))

;; == window-minibuffer returns the minibuffer window ==
(let ((mw (minibuffer-window)))
  (qa (windowp mw) t)
  (qa (window-minibuffer-p mw) t))

;; == window-next-sibling — batch: selected-window's sibling is the minibuffer ==
(let ((w (selected-window))
      (mw (minibuffer-window)))
  (qa (window-next-sibling w) mw))

;; == window-prev-sibling — nil for the left-most sibling ==
(let ((w (selected-window)))
  (qa (window-prev-sibling w) nil))

;; == window-buffer returns the right buffer ==
(let ((buf (generate-new-buffer " *t*"))
      (w (selected-window)))
  (unwind-protect
      (progn
        (set-window-buffer w buf)
        (qa (eq (window-buffer w) buf) t))
    (kill-buffer buf)))

;; == window-start / window-end / window-point ==
(let ((w (selected-window)))
  ;; point-min ≤ start ≤ end ≤ point-max
  (qa (<= (window-start w) (window-end w)) t)
  (qa (<= (window-start w) (window-point w)) t)
  (qa (<= (window-point w) (window-end w)) t))

;; == window-use-time is a number ==
(let ((w (selected-window)))
  (qa (integerp (window-use-time w)) t))

;; == window-old-point — nil before first display ==
(let ((w (selected-window)))
  ;; a number (or nil if never displayed)
  (qa (or (null (window-old-point w))
          (integerp (window-old-point w)))
      t))

;; == frame vars ==
(qa (fboundp 'framep) t)
(qa (fboundp 'selected-frame) t)
(qa (fboundp 'frame-parameter) t)
(qa (fboundp 'frame-parameters) t)


;; == window-height / width are ints ==
(let ((w (selected-window)))
  (qa (integerp (window-height w)) t)
  (qa (integerp (window-width w)) t)
  (qa (integerp (window-total-height w)) t)
  (qa (integerp (window-total-width w)) t)
  (qa (integerp (window-body-height w)) t)
  (qa (integerp (window-body-width w)) t))

;; window-safe-p isn't a fn in 31.1
(qa (fboundp 'window-safe-p) nil)
(let ((sw (selected-window))
      (mw (minibuffer-window)))
  ;; they're different objects
  (qa (eq sw mw) nil))

;; Window parameter keys/order, minibuffer navigation and pixels (#152).
(defmacro qa152-window (&rest body)
  `(let ((qa152-w (split-window)))
     (unwind-protect (progn ,@body) (delete-window qa152-w))))
(qa (window-parameter nil 5) nil)
(qa (qa152-window
      (set-window-parameter qa152-w 'a 1)
      (set-window-parameter qa152-w 'b 2)
      (let ((before (window-parameters qa152-w)))
        (set-window-parameter qa152-w 'a 3)
        (set-window-parameter qa152-w 'b nil)
        (list before (window-parameters qa152-w))))
    '(((b . 2) (a . 1)) ((b) (a . 3))))
(qa (qa152-window
      (let ((key (copy-sequence "key")))
        (set-window-parameter qa152-w key 'string)
        (set-window-parameter qa152-w 5 'number)
        (set-window-parameter qa152-w nil 'nil-key)
        (list (window-parameter qa152-w key)
              (window-parameter qa152-w (copy-sequence key))
              (window-parameter qa152-w 5)
              (window-parameter qa152-w nil)))) '(string nil number nil-key))
(qa (qa152-window
      (set-window-parameter qa152-w 'a 1)
      (let ((copy (window-parameters qa152-w)))
        (setcdr (car copy) 'changed)
        (setcar (car copy) 'renamed)
        (window-parameter qa152-w 'a))) 1)
(qa (let ((w (split-window)))
      (delete-window w)
      (set-window-parameter w 5 'dead-value)
      (window-parameter w 5)) 'dead-value)
(qa-err-data (window-parameter 5 "key") 'wrong-type-argument '(windowp 5))
(qa-err-data (set-window-parameter 5 "key" 1) 'wrong-type-argument '(windowp 5))
(qa (list (window-left nil) (window-right nil)
          (window-left (minibuffer-window)) (window-right (minibuffer-window))) '(nil nil nil nil))
(qa (qa152-window
      (let ((first (selected-window)) (mini (minibuffer-window)))
        (list (eq (window-right first) qa152-w)
              (eq (window-left qa152-w) first)
              (eq (window-next-sibling (frame-root-window)) mini)
              (null (window-right (frame-root-window)))
              (null (window-left mini))))) '(t t t t t))
(qa (qa152-window
      (let ((first (selected-window)) (mini (minibuffer-window)))
        (list (eq (next-window first) qa152-w)
              (eq (next-window qa152-w) first)
              (eq (next-window qa152-w t) mini)
              (eq (next-window mini) first)
              (eq (previous-window mini) qa152-w)
              (eq (previous-window first t) mini)
              (eq (next-window mini t) first)
              (eq (next-window qa152-w 'never) first)
              (eq (previous-window first 'never) qa152-w)))) '(t t t t t t t t t))
(qa (let ((w (selected-window)) (mini (minibuffer-window)))
      (mapcar (lambda (frames)
                (and (eq (next-window w t frames) mini)
                     (eq (previous-window mini nil frames) w)))
              (list nil t 'visible 0 'bogus (selected-frame)))) '(t t t t t t))
(qa-err-data (next-window 5 t) 'wrong-type-argument '(window-live-p 5))
(qa-err-data (previous-window 5 t) 'wrong-type-argument '(window-live-p 5))
(qa-err-data (window-display-table "a")
             'wrong-type-argument '(window-live-p "a"))
(qa-err-data (window-absolute-pixel-position nil "a\\b")
             'error '("a\\b is not a live window"))
(qa (window-text-pixel-size nil nil nil nil nil t) '(0 . 1))
(qa (window-text-pixel-size nil nil nil nil nil 'mode-line) '(0 . 1))
(qa (window-text-pixel-size (minibuffer-window) nil nil nil nil t) '(0 . 0))

(qa (let ((mode-line-format nil) (header-line-format "H") (tab-line-format "T"))
      (mapcar (lambda (mode) (window-text-pixel-size nil nil nil nil nil mode))
              '(nil t mode-line header-line tab-line bogus)))
    '((0 . 0) (0 . 2) (0 . 0) (0 . 1) (0 . 1) (0 . 0)))
(qa (window-text-pixel-size nil '(1 . 0)) '(0 . 0))
(qa (window-text-pixel-size nil '(1 . 2)) '(0 0 1))
(qa (window-text-pixel-size nil '(1 . -2)) '(0 0 1))
(qa-err-data (window-text-pixel-size nil "x") 'wrong-type-argument '(integer-or-marker-p "x"))
(qa-err-data (window-text-pixel-size nil 1.5) 'wrong-type-argument '(integer-or-marker-p 1.5))
(qa-err-data (window-text-pixel-size nil '("x" . 0)) 'wrong-type-argument '(integer-or-marker-p "x"))
(qa-err-data (window-text-pixel-size nil '(1 . bad)) 'wrong-type-argument '(fixnump bad))
(qa-err-data (window-text-pixel-size nil nil "x") 'wrong-type-argument '(integer-or-marker-p "x"))
(qa-err-data (window-text-pixel-size nil nil '(1 . 0)) 'wrong-type-argument '(integer-or-marker-p (1 . 0)))
(qa-err-data (window-text-pixel-size nil (make-marker)) 'error '("Marker does not point anywhere"))
(qa-err-data (window-pixel-edges 5) 'error '("5 is not a valid window"))
(qa (qa152-window (listp (window-pixel-edges (window-parent qa152-w)))) t)
(qa (qa152-window
      (set-window-parameter qa152-w 'mode-line-format 'none)
      (window-text-pixel-size qa152-w nil nil nil nil t)) '(0 . 0))
(qa (qa152-window
      (let ((mode-line-format nil))
        (set-window-parameter qa152-w 'mode-line-format "M")
        (window-text-pixel-size qa152-w nil nil nil nil t))) '(0 . 1))
(qa (with-temp-buffer
      (setq-local mode-line-format nil)
      (let ((current (current-buffer)))
        (list (window-text-pixel-size nil nil nil nil nil t)
              (eq current (current-buffer))))) '((0 . 1) t))
(qa (window-text-pixel-size nil '(1 . 4294967296)) '(0 . 0))

(qa (save-window-excursion
      (with-temp-buffer
        (set-window-buffer (selected-window) (current-buffer))
        (insert "hello\nworld")
        (list (window-text-pixel-size)
              (save-restriction (narrow-to-region 2 4) (window-text-pixel-size)))))
    '((5 . 2) (2 . 1)))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert (propertize "x" 'display "MMMMMMMM"))
     (window-text-pixel-size window)))
 '(64 . 16))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert
      (propertize
       "x" 'display
       '(image :type svg :data
               "<svg xmlns='http://www.w3.org/2000/svg' width='30' height='40'/>"
               :width 30 :height 40)))
     (window-text-pixel-size window)))
 '(30 . 40))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert "\nx")
     (list (window-text-pixel-size window t)
           (window-text-pixel-size window))))
 '((8 . 16) (8 . 32)))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert "x\n")
     (list (window-text-pixel-size window nil t)
           (window-text-pixel-size window))))
 '((8 . 16) (8 . 32)))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert "abc")
     (let* ((zero (window-text-pixel-size window (cons (point-min) 0)))
            (offset (window-text-pixel-size window (cons (point-min) 20)))
            (zero-list
             (and (consp zero) (consp (cdr zero)) (consp (cddr zero))
                  (null (cdddr zero))))
            (offset-list
             (and (consp offset) (consp (cdr offset)) (consp (cddr offset))
                  (null (cdddr offset))))
            (offset-start (and offset-list (nth 2 offset))))
       (list zero-list (car zero) offset-list (car offset) offset-start))))
 '(t 24 t 24 1))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert " \n \nx")
     (let ((from (window-text-pixel-size window t))
           (full (window-text-pixel-size window)))
       (erase-buffer)
       (insert "x\n \n")
       (list from full
             (window-text-pixel-size window nil t)
             (window-text-pixel-size window)))))
 '((8 . 16) (8 . 48) (8 . 16) (8 . 48)))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (setq-local line-spacing 12)
     (insert "first\nsecond")
     (window-text-pixel-size window)))
 '(48 . 56))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (insert "first" (propertize "\n" 'line-height 30) "second")
     (window-text-pixel-size window)))
 '(48 . 46))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-width 8)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (setq-local truncate-lines nil)
     (insert (make-string 500 ?x))
     (let ((wrapped-height (cdr (window-text-pixel-size window))))
       (setq-local truncate-lines t)
       (list (> wrapped-height 16)
             (cdr (window-text-pixel-size window))))))
 '(t 16))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'left-fringe 8)
   (set-frame-parameter nil 'right-fringe 8)
   (set-frame-parameter nil 'vertical-scroll-bars 'right)
   (set-frame-parameter nil 'scroll-bar-width 8)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (set-window-margins window 0 0)
     (list (- (window-total-width window) (window-body-width window))
           (= (window-width window) (window-body-width window))
           (< (window-body-width window t) (window-pixel-width window))
           (= (window-text-width window) (window-body-width window)))))
 '(3 t t t))

(qa
 (let ((window (selected-window)))
   (set-frame-parameter nil 'window-system 'gpui)
   (set-frame-parameter nil 'menu-bar-lines 0)
   (set-frame-parameter nil 'tool-bar-lines 0)
   (set-frame-parameter nil 'tab-bar-lines 0)
   (set-frame-parameter nil 'char-height 16)
   (with-temp-buffer
     (set-window-buffer window (current-buffer))
     (let ((body-lines (window-body-height window))
           (body-pixels (window-body-height window t))
           (text-pixels (window-text-height window t))
           (old-edges (window-inside-pixel-edges window)))
       (set-window-scroll-bars window 13 'right 8 'bottom)
       (let ((edges (window-inside-pixel-edges window)))
         (list (- body-lines (window-body-height window))
               (- body-pixels (window-body-height window t))
               (- text-pixels (window-text-height window t))
               (- (nth 3 old-edges) (nth 3 edges))
               (= (window-screen-lines)
                  (/ (float (- (nth 3 edges) (nth 1 edges)))
                     (default-line-height))))))))
 '(1 8 8 8 t))

;; Text measurement keeps the buffer's TAB width after the variable is uninterned.
(qa (let ((window (selected-window)))
      (with-temp-buffer
        (setq-local tab-width 4)
        (set-window-buffer window (current-buffer))
        (insert "\t")
        (let ((before (window-text-pixel-size window)))
          (unintern 'tab-width obarray)
          (equal before (window-text-pixel-size window)))))
    t)

(qa (save-window-excursion
      (let ((shown (window-buffer))
            (window (split-window)))
        (delete-window window)
        (with-temp-buffer
          (list (force-window-update)
                (force-window-update (selected-window))
                (force-window-update shown)
                (force-window-update (buffer-name shown))
                (force-window-update (current-buffer))
                (force-window-update (buffer-name))
                (force-window-update window)))))
    '(t t t t nil nil nil))

(qa (save-window-excursion
      (with-temp-buffer
        (insert "first\nsecond\n")
        (goto-char (point-min))
        (let ((shown (current-buffer)))
          (set-window-buffer (selected-window) shown)
          (with-temp-buffer
            (let ((message (condition-case err
                               (move-to-window-line-top-bottom 1)
                             (error (error-message-string err)))))
              (list message (with-current-buffer shown (point))))))))
    '("move-to-window-line called from unrelated buffer" 1))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (insert "A\nB\nC\nD")
        (set-window-start nil 3)
        (let ((recenter-positions '(2 top 1))
              (recenter-last-op nil)
              (scroll-margin 0)
              (this-command 'move-to-window-line-top-bottom)
              (last-command nil))
          (list (move-to-window-line-top-bottom '(1)) (point)
                (move-to-window-line-top-bottom) (point)
                (progn (setq last-command this-command)
                       (move-to-window-line-top-bottom))
                (point)
                (move-to-window-line-top-bottom) (point)))))
    '(1 5 2 7 0 3 1 5))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (dotimes (_ 80) (insert "line\n"))
        (set-window-start nil 1)
        (narrow-to-region 31 391)
        (goto-char 251)
        (let ((expected (- (point) (* 5 (/ (window-body-height) 2)))))
          (list (move-to-window-line 0)
                (= (point) expected)
                (= (window-start) expected)))))
    '(0 t t))

(qa-err-data (posn-at-point (make-marker)) 'error '("Marker does not point anywhere"))

(qa
 (let ((buffer (generate-new-buffer "qa-display-action"))
       events)
   (unwind-protect
       (save-window-excursion
         (let ((display-buffer-overriding-action
                (cons (lambda (_buffer alist)
                        (push (list 'override (assq 'user alist)) events)
                        nil)
                      '((choice . override))))
               (display-buffer-alist
                (list (list "^qa-display-action$"
                            (lambda (buf alist)
                              (push (list 'user
                                          (assq 'choice alist)
                                          (assq 'supplied alist)) events)
                              (set-window-buffer (selected-window) buf)
                              (selected-window))
                            '(user . t))))
               (display-buffer-base-action
                (cons (lambda (_buffer _alist) (push 'base events) nil) nil)))
           (list (eq (display-buffer
                      buffer (cons (lambda (_buffer _alist)
                                     (push 'explicit events) nil)
                                   '((supplied . t))))
                     (selected-window))
                 (reverse events))))
     (kill-buffer buffer)))
 '(t ((override (user . t)) (user (choice . override) (supplied . t)))))

(qa
 (mapcar
  (lambda (select)
    (save-window-excursion
      (delete-other-windows)
      (let* ((original (selected-window))
             (other (split-window-below))
             (post-command-hook nil)
             (window (display-buffer
                      (window-buffer other)
                      (list (lambda (_buffer _alist) other)
                            (cons 'post-command-select-window select))))
             (before (list (eq window other) (eq (selected-window) original)
                           (length post-command-hook))))
        (unless select (select-window other 'norecord))
        (run-hooks 'post-command-hook)
        (list before (eq (selected-window) (if select other original))
              (length post-command-hook)))))
  '(t nil))
 '(((t t 1) t 0) ((t t 1) t 0)))

(qa
 (let ((buffer (generate-new-buffer "qa-special-display"))
       events)
   (unwind-protect
       (save-window-excursion
         (let ((special-display-buffer-names
                (list (list (buffer-name buffer) '(exact . t))))
               (special-display-regexps '(("^qa-special-" (regex . t))))
               (special-display-function
                (lambda (buf params)
                  (push (list (eq buf buffer) params) events)
                  (selected-window)))
               (fallback (lambda (_buf _alist)
                           (push 'explicit events)
                           (selected-window))))
           (list (eq (display-buffer buffer (list fallback)) (selected-window))
                 (let ((special-display-buffer-names nil))
                   (eq (display-buffer buffer (list fallback)) (selected-window)))
                 (nreverse events))))
     (kill-buffer buffer)))
 '(t t ((t ((exact . t))) (t ((regex . t))))))

(qa
 (let ((buffer (generate-new-buffer "qa-same-window")))
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (split-window-below)
         (let ((same-window-buffer-names (list (buffer-name buffer)))
               (same-window-regexps nil)
               (original (selected-window)))
           (eq (display-buffer buffer) original)))
     (kill-buffer buffer)))
 t)

(qa
 (mapcar
  (lambda (setting)
    (let ((target (generate-new-buffer "qa-popup-target"))
          calls)
      (unwind-protect
          (save-window-excursion
            (delete-other-windows)
            (let* ((frame (selected-frame))
                   (pop-up-frames setting)
                   (pop-up-windows nil)
                   (pop-up-frame-function
                    (lambda ()
                      (push (eq (current-buffer) target) calls)
                      frame))
                   (window (display-buffer target)))
              (list (eq (window-frame window) frame)
                    (eq (window-buffer window) target)
                    (eq (display-buffer target) window)
                    calls)))
        (kill-buffer target))))
  '(t graphic-only nil))
 (list '(t t t (t))
       (list t t t (when (display-graphic-p) '(t)))
       '(t t t nil)))

(qa
 (save-window-excursion
   (delete-other-windows)
   (let* ((first (selected-window))
          (second (split-window-below)))
     (with-temp-buffer
       (let ((caller (current-buffer)))
         (list (save-selected-window
                 (select-window second)
                 'result)
               (eq (selected-window) first)
               (eq (current-buffer) caller)
               (progn
                 (select-window second)
                 (save-selected-window
                   (delete-window second)
                   (eq (selected-window) first))))))))
 '(result t t t))

(qa
 (let ((buffer (generate-new-buffer "qa-display-options"))
       events)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((display-buffer-overriding-action nil)
                (display-buffer-alist nil)
                (display-buffer-base-action nil)
                (window
                 (display-buffer
                  buffer
                  (list 'display-buffer-below-selected
                        '(dedicated . t)
                        '(window-parameters . ((qa-option . 42)))
                        (cons 'body-function
                              (lambda (displayed)
                                (push (list (eq (window-buffer displayed) buffer)
                                            inhibit-read-only inhibit-modification-hooks)
                                      events)
                                (with-current-buffer buffer (insert "filled"))))
                        (cons 'window-height
                              (lambda (displayed)
                                (push (list 'resize (window-live-p displayed)) events)))
                        '(preserve-size . (nil . t))))))
           (list (window-dedicated-p window)
                 (window-parameter window 'qa-option)
                 events
                 (with-current-buffer buffer (buffer-string))
                 (not (null (window-preserved-size window))))))
     (kill-buffer buffer)))
 '(t 42 ((resize t) (t t t)) "filled" t))

(qa
 (save-window-excursion
   (delete-other-windows)
   (with-temp-buffer
     (dotimes (_ 100) (insert "x\n"))
     (set-window-buffer nil (current-buffer))
     (let ((next-screen-context-lines 2))
       (mapcar
        (lambda (formats)
          (let ((mode-line-format (nth 0 formats))
                (header-line-format (nth 1 formats))
                (tab-line-format (nth 2 formats)))
            (set-window-start nil 1)
            (goto-char 1)
            (let ((lines (- (window-body-height) next-screen-context-lines)))
              (scroll-up)
              (list (= (window-start) (+ 1 (* 2 lines)))
                    (= (point) (window-start))))))
        '((nil nil nil) ("mode" nil nil)
          ("mode" "header" nil) ("mode" "header" "tab"))))))
 '((t t) (t t) (t t) (t t)))

(qa
 (save-window-excursion
   (with-temp-buffer
     (set-window-buffer nil (current-buffer))
     (insert "one\ntwo\nthree")
     (let ((old-up (symbol-function 'scroll-up))
           (old-down (symbol-function 'scroll-down))
           (scroll-error-top-bottom t)
           (goal-column nil)
           events)
       (unwind-protect
           (progn
             (fset 'scroll-up (lambda (arg)
                               (push (list 'up arg) events)
                               (signal 'end-of-buffer nil)))
             (fset 'scroll-down (lambda (arg)
                                 (push (list 'down arg) events)
                                 (signal 'beginning-of-buffer nil)))
             (mapcar (lambda (form)
                       (goto-char 6)
                       (setq events nil)
                       (let ((result (apply (car form) (cdr form))))
                         (list result (point) events)))
                     '((scroll-up-command nil)
                       (scroll-up-command 3)
                       (scroll-up-command -2)
                       (scroll-down-command nil)
                       (scroll-down-command 3)
                       (scroll-down-command -2))))
         (fset 'scroll-up old-up)
         (fset 'scroll-down old-down)))))
 '((14 14 ((up nil))) (1 14 ((up 3))) (-1 1 ((down 2)))
   (1 1 ((down nil))) (-2 1 ((down 3))) (0 14 ((up 2)))))

(qa
 (save-window-excursion
   (delete-other-windows)
   (with-temp-buffer
     (dotimes (_ 100) (insert "x\n"))
     (set-window-buffer nil (current-buffer))
     (let* ((next-screen-context-lines 2)
            (scroll-preserve-screen-position nil)
            (scroll-margin 0)
            (height (window-body-height))
            (target (+ 1 (* 2 (+ (- 40 (/ height 2)) (max 1 (- height 2)))))))
       (set-window-start nil 1)
       (goto-char 81)
       (scroll-up)
       (let ((forward (list (= (window-start) target) (= (point) target))))
         (set-window-start nil 61)
         (goto-char 5)
         (scroll-up 0)
         (let ((zero (list (window-start) (point))))
           (set-window-start nil 61)
           (goto-char 1)
           (let ((boundary (condition-case err (scroll-down 1)
                             (beginning-of-buffer (car err)))))
             (list forward zero boundary (window-start))))))))
 '((t t) (1 5) beginning-of-buffer 61))

(qa
 (save-window-excursion
   (with-temp-buffer
     (dotimes (_ 8) (insert "x\n"))
     (set-window-buffer nil (current-buffer))
     (set-window-start nil 1)
     (goto-char 1)
     (let ((next-screen-context-lines 100))
       (scroll-up)
       (list (point) (window-start)))))
 '(3 3))

(qa
 (save-window-excursion
   (delete-other-windows)
   (with-temp-buffer
     (dotimes (_ 100) (insert "abcd\n"))
     (set-window-buffer nil (current-buffer))
     (let* ((scroll-margin 3)
            (scroll-preserve-screen-position nil)
            (height (window-body-height))
            (backward-point (+ 1 (* 5 (- height 4)))))
       (goto-char 1)
       (set-window-start nil 1)
       (scroll-up 1)
       (let ((forward (list (point) (window-start))))
         (goto-char (+ 1 (* 5 (- height 2))))
         (scroll-down height)
         (list forward (= (point) backward-point) (window-start))))))
 '((21 6) t 1))

(qa
 (let ((target (generate-new-buffer "qa-pop-target"))
       (hidden (generate-new-buffer "qa-pop-hidden"))
       events)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((other (split-window-below))
                (display-buffer-overriding-action nil)
                (display-buffer-alist nil)
                (display-buffer-base-action nil)
                (action (list (lambda (buffer _alist)
                                (push (eq buffer target) events)
                                (set-window-buffer other buffer)
                                other))))
           (list (eq (pop-to-buffer target action t) target)
                 (eq (selected-window) other)
                 (eq (current-buffer) target)
                 events
                 (eq (pop-to-buffer hidden
                                    '(display-buffer-no-window (allow-no-window . t)))
                     hidden)
                 (eq (selected-window) other)
                 (eq (current-buffer) hidden)
                 (not (get-buffer-window hidden)))))
     (kill-buffer target)
     (kill-buffer hidden)))
 '(t t t (t) t t t t))

(qa
 (let ((shown (generate-new-buffer "qa-switch-target"))
       (hidden (generate-new-buffer "qa-switch-hidden"))
       events)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((original (selected-window))
                (other (split-window-below))
                (display-buffer-overriding-action nil)
                (display-buffer-alist
                 (list (list "^qa-switch-target$"
                             (lambda (buffer _alist)
                               (push (eq buffer shown) events)
                               (set-window-buffer other buffer)
                               other))
                       '("^qa-switch-hidden$" display-buffer-no-window
                         (allow-no-window . t))))
                (display-buffer-base-action nil)
                (switch-to-buffer-obey-display-actions t))
           (list (eq (switch-to-buffer shown t t) shown)
                 (eq (selected-window) other)
                 (eq (current-buffer) shown)
                 (eq (switch-to-buffer hidden t) hidden)
                 (eq (selected-window) other)
                 (eq (current-buffer) hidden)
                 (not (get-buffer-window hidden))
                 events
                 (let ((switch-to-buffer-obey-display-actions nil))
                   (select-window original)
                   (set-window-dedicated-p original t)
                   (condition-case err (switch-to-buffer shown nil t)
                     (user-error (cadr err)))))))
     (kill-buffer shown)
     (kill-buffer hidden)))
 '(t t t t t t t (t) "Cannot switch buffers in a dedicated window"))

(qa
 (let ((first (generate-new-buffer "qa-switch-position-first"))
       (second (generate-new-buffer "qa-switch-position-second"))
       (switch-to-buffer-obey-display-actions nil)
       (switch-to-buffer-preserve-window-point t))
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (switch-to-buffer first)
         (dotimes (_ 30) (insert "abc\n"))
         (set-window-start nil 9)
         (goto-char 14)
         (switch-to-buffer second)
         (with-current-buffer first (goto-char 60))
         (switch-to-buffer first)
         (list (point) (window-start)))
     (kill-buffer first)
     (kill-buffer second)))
 '(14 9))

(qa
 (let ((target (generate-new-buffer "qa-other-display"))
       events)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((original (selected-window))
                (other (split-window-below))
                (pop-up-windows nil)
                (display-buffer-overriding-action nil)
                (display-buffer-base-action nil)
                (display-buffer-alist
                 (list (list "^qa-other-display$"
                             (lambda (buffer _alist)
                               (push pop-up-windows events)
                               (set-window-buffer other buffer)
                               other)))))
           (list (eq (switch-to-buffer-other-window target t) target)
                 (eq (selected-window) other)
                 (not pop-up-windows)
                 (progn
                   (select-window original)
                   (eq (switch-to-buffer-other-frame target t) target))
                 (eq (selected-window) other)
                 (progn
                   (select-window original)
                   (eq (display-buffer-other-frame target) other))
                 (eq (selected-window) original)
                 (nreverse events))))
     (kill-buffer target)))
 '(t t t t t t t (t nil nil)))

(qa
 (let ((first (generate-new-buffer "qa-buffer-margins-first"))
       (second (generate-new-buffer "qa-buffer-margins-second")))
   (unwind-protect
       (save-window-excursion
         (with-current-buffer first
           (setq-local left-margin-width 3 right-margin-width 2))
         (with-current-buffer second
           (setq-local left-margin-width 1 right-margin-width 0))
         (set-window-buffer nil first)
         (let ((initial (window-margins)))
           (set-window-buffer nil second t)
           (let ((retained (window-margins)))
             (set-window-buffer nil second)
             (let ((reset (window-margins)))
               (display-buffer first '(display-buffer-same-window))
               (list initial retained reset (window-margins)
                     (not (null (assq second (window-prev-buffers)))))))))
     (kill-buffer first)
     (kill-buffer second)))
 '((3 . 2) (3 . 2) (1) (3 . 2) t))

(qa
 (let* ((frame (selected-frame))
        (old-visible (symbol-function 'make-frame-visible))
        (old-raise (symbol-function 'raise-frame))
        (old-selected (symbol-function 'selected-frame))
        (old-parameter (symbol-function 'frame-parameter))
        no-focus-on-map no-accept-focus events)
   (unwind-protect
       (progn
         (fset 'make-frame-visible (lambda (_frame) (push 'visible events)))
         (fset 'raise-frame (lambda (_frame) (push 'raise events)))
         (fset 'frame-parameter
               (lambda (target parameter)
                 (cond
                  ((eq parameter 'no-focus-on-map) no-focus-on-map)
                  ((eq parameter 'no-accept-focus) no-accept-focus)
                  (t (funcall old-parameter target parameter)))))
         (window--maybe-raise-frame frame)
         (fset 'selected-frame (lambda () 'another-frame))
         (setq no-focus-on-map t)
         (window--maybe-raise-frame frame)
         (setq no-focus-on-map nil no-accept-focus t)
         (window--maybe-raise-frame frame)
         (setq no-accept-focus nil)
         (window--maybe-raise-frame frame)
         (nreverse events))
     (fset 'make-frame-visible old-visible)
     (fset 'raise-frame old-raise)
     (fset 'selected-frame old-selected)
     (fset 'frame-parameter old-parameter)))
 '(visible visible visible visible raise))

(qa
 (let* ((base (generate-new-buffer "qa-window-base"))
        (indirect (make-indirect-buffer base "qa-window-indirect")))
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((first (selected-window))
                (second (split-window-below))
                (display-buffer-overriding-action nil)
                (display-buffer-alist nil)
                (display-buffer-base-action nil)
                (action '(display-buffer-reuse-window (reuse-indirect . buffer))))
           (set-window-buffer first indirect)
           (set-window-buffer second base)
           (list (equal (get-buffer-window-list base 'nomini nil t)
                        (list second first))
                 (equal (get-buffer-window-list indirect 'nomini nil t)
                        (list first first second))
                 (eq (display-buffer base action) second)
                 (progn
                   (set-window-buffer second (get-buffer-create "*scratch*"))
                   (eq (display-buffer base action) first))
                 (eq (window-buffer first) indirect))))
     (kill-buffer indirect)
     (kill-buffer base)))
 '(t t t t t))

(qa
 (let ((origin (generate-new-buffer "qa-quit-origin"))
        (temporary (generate-new-buffer "qa-quit-temporary"))
        events)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let* ((original-window (selected-window))
                (other (split-window-below))
                (display-buffer-overriding-action nil)
                (display-buffer-alist nil)
                (display-buffer-base-action nil))
           (with-current-buffer origin (dotimes (_ 30) (insert "abc\n")))
           (with-current-buffer temporary
             (add-hook 'quit-window-hook
                       (lambda () (push (eq (current-buffer) temporary) events)) nil t))
           (set-window-buffer other origin)
           (set-window-start other 9)
           (set-window-point other 14)
           (display-buffer temporary
                           (list (lambda (buffer alist)
                                   (window--display-buffer buffer other 'reuse alist))))
           (let ((result (quit-window nil other)))
             (list result (window-live-p other)
                   (when (window-live-p other)
                     (list (eq (window-buffer other) origin)
                           (window-start other) (window-point other)))
                   (eq (selected-window) original-window)
                   (buffer-live-p temporary) events))))
     (kill-buffer origin)
     (kill-buffer temporary)))
 '(nil t (t 9 14) t t (t)))

(qa
 (with-temp-buffer
   (save-window-excursion
     (delete-other-windows)
     (let ((selected (selected-window))
           (other (split-window-below)))
       (set-window-buffer selected (current-buffer))
       (set-window-buffer other (current-buffer))
       (insert "abcdef")
       (narrow-to-region 2 5)
       (goto-char 3)
       (list (set-window-point other 0) (window-point other)
             (set-window-point other 99) (window-point other)
             (point)
             (let ((marker (copy-marker 4)))
               (eq (set-window-point other marker) marker))
             (window-point other)
             (set-window-point selected 99) (point)
             (with-temp-buffer
               (insert "abc")
               (let ((marker (copy-marker 3)))
                 (list (set-window-point selected marker)
                       (eq (set-window-point other marker) marker)
                       (window-point selected)
                       (window-point other))))
             (condition-case err
                 (set-window-point other (expt 2 100))
               (wrong-type-argument (cadr err)))))))
 '(0 2 99 5 3 t 4 99 5 (3 t 3 3) integer-or-marker-p))

(qa
 (with-temp-buffer
   (save-window-excursion
     (delete-other-windows)
     (let ((other (split-window-below)))
       (set-window-buffer other (current-buffer))
       (insert "abcdef")
       (narrow-to-region 2 5)
       (with-temp-buffer
         (insert "abc")
         (let ((marker (copy-marker 3)))
           (list (set-window-start other 0) (window-start other)
                 (set-window-start other 99 t) (window-start other)
                 (eq (set-window-start other marker) marker)
                 (window-start other)
                 (condition-case err
                     (set-window-start other (expt 2 100))
                   (wrong-type-argument (cadr err)))))))))
 '(0 2 99 5 t 3 integer-or-marker-p))

(qa
 (with-temp-buffer
   (save-window-excursion
     (delete-other-windows)
     (set-window-buffer (selected-window) (current-buffer))
     (insert "abcdef")
     (let ((other (split-window-below)))
       (set-window-point other 4)
       (set-window-start other 3)
       (goto-char 1)
       (insert "X")
       (let ((after-insert (list (window-point other) (window-start other))))
         (goto-char (window-point other))
         (insert "Y")
         (let ((at-point (list (window-point other) (window-start other))))
           (delete-region 1 4)
           (list after-insert at-point
                 (list (window-point other) (window-start other))))))))
 '((5 4) (5 4) (2 1)))

(qa
 (with-temp-buffer
   (save-window-excursion
     (delete-other-windows)
     (set-window-buffer (selected-window) (current-buffer))
     (insert "abcdefgh")
     (let ((other (split-window-below)))
       (set-window-point other 5)
       (set-window-start other 4)
       (setq buffer-undo-list nil)
       (delete-region 2 7)
       (let ((after-delete (list (window-point other) (window-start other))))
         (primitive-undo 1 buffer-undo-list)
         (list after-delete (buffer-string)
               (window-point other) (window-start other))))))
 '((2 2) "abcdefgh" 5 4))

(qa
 (let ((saved-tabs (frame-parameter nil 'tabs))
       (tab-bar-tabs-function #'tab-bar-tabs))
   (unwind-protect
       (progn
         (set-frame-parameter nil 'tabs
                              (list '(current-tab (name . "a"))
                                    '(tab (name . "b"))
                                    '(tab (name . "c"))))
         (tab-bar-move-tab-to -1 (copy-marker 1))
         (list (condition-case err (tab-bar-move-tab-to 1 "bad")
                 (wrong-type-argument err))
               (condition-case err (tab-bar-move-tab-to 1 99)
                 (user-error (car err)))
               (mapcar (lambda (tab) (alist-get 'name (cdr tab)))
                       (frame-parameter nil 'tabs))))
     (set-frame-parameter nil 'tabs saved-tabs)))
 '((wrong-type-argument number-or-marker-p "bad") user-error ("b" "c" "a")))

(princ (qa--done))
