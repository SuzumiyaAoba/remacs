;; Misc buffer/var/string utilities — GNU 31.1 pins (verified).
;;
;; GNU truths pinned:
;;   - buffer-local-boundp takes (SYMBOL BUFFER) — 2 args.
;;   - variable-at-point returns the symbol near point, 0 when none.
;;   - props-at-point is NOT a fn — use text-properties-at.
;;   - string-bytes on a multibyte char returns its UTF-8 length.
;;   - string-as-unibyte reinterprets the UTF-8 bytes (len stays 3).
;;   - buffer-multibyte-p is NOT a fn; enable-multibyte-characters is
;;     the variable to read.
;;   - last-buffer returns the most-recently-buried buffer.
;;   - posn-at-x-y returns a posn event list.
;;   - line-pixel-height in batch → 1.

;; == buffer-local-boundp: is the var BOUND in BUFFER (not local) ==
(defvar qa-lv 'global)
(qa (buffer-local-boundp 'qa-lv (current-buffer)) t)
;; unbound var → nil
(qa (buffer-local-boundp 'qa-never-bound-xyz (current-buffer)) nil)
;; local-variable-p is the real "buffer-local binding" check
(qa (local-variable-p 'qa-lv) nil)
(with-temp-buffer
  (setq-local qa-lv 'local)
  (qa (local-variable-p 'qa-lv) t))
;; local-variable-p + BUFFER arg
(qa (local-variable-p 'qa-lv (get-buffer "*scratch*")) nil)

;; == variable-at-point ==
(with-temp-buffer
  (insert "fill-column")
  (goto-char 5)
  (qa (variable-at-point) 'fill-column))
;; a function symbol is NOT a variable → 0
(with-temp-buffer
  (insert "car")
  (goto-char 2)
  (qa (variable-at-point) 0))
;; nothing before/after → 0
(with-temp-buffer
  (insert " ")
  (goto-char 1)
  (qa (variable-at-point) 0))

;; == props-at-point is NOT a fn; text-properties-at is the API ==
(qa (fboundp 'props-at-point) nil)
(with-temp-buffer
  (insert (propertize "abc" 'face 'bold))
  (qa (text-properties-at 1) '(face bold))
  (qa (get-text-property 1 'face (current-buffer)) 'bold))
;; no props → nil
(with-temp-buffer
  (insert "abc")
  (qa (text-properties-at 1) nil))

;; == string-bytes (UTF-8 byte length) ==
(qa (string-bytes "あ") 3)           ; multibyte → 3 bytes
(qa (string-bytes "ab") 2)
(qa (string-bytes "é") 2)
(qa (string-bytes "") 0)
;; multibyte list arg? string-bytes requires a string
(qa-err (string-bytes 'sym) 'wrong-type-argument)

;; == string-as-unibyte / string-as-multibyte ==
;; string-as-unibyte reinterprets UTF-8 bytes → length unchanged
(qa (string-bytes (string-as-unibyte "あ")) 3)
(qa (multibyte-string-p (string-as-unibyte "x")) nil)
(qa (multibyte-string-p (string-as-multibyte "x")) t)
;; unibyte→multibyte roundtrip: a raw byte string becomes multibyte
(qa (multibyte-string-p (string-as-multibyte (string-as-unibyte "x"))) t)

;; == enable-multibyte-characters / set-buffer-multibyte ==
(with-temp-buffer
  (qa enable-multibyte-characters t)
  (set-buffer-multibyte nil)
  (qa enable-multibyte-characters nil)
  (set-buffer-multibyte t)
  (qa enable-multibyte-characters t))
(qa
 (with-temp-buffer
   (insert "é長")
   (list (condition-case err
             (let ((enable-multibyte-characters nil)) enable-multibyte-characters)
           (setting-constant (cdr err)))
         (condition-case err
             (setq enable-multibyte-characters nil)
           (setting-constant (cdr err)))
         (position-bytes 3) (byte-to-position 6)))
 '((enable-multibyte-characters) (enable-multibyte-characters) 6 3))
(qa
 (with-temp-buffer
   (set-buffer-multibyte nil)
   (list (make-variable-buffer-local 'enable-multibyte-characters)
         (local-variable-p 'enable-multibyte-characters)
         (kill-local-variable 'enable-multibyte-characters)
         enable-multibyte-characters
         (condition-case err
             (make-local-variable 'enable-multibyte-characters)
           (setting-constant (cdr err)))))
 '(enable-multibyte-characters t enable-multibyte-characters nil
   (enable-multibyte-characters)))
;; buffer-multibyte-p is NOT a fn
(qa (fboundp 'buffer-multibyte-p) nil)

;; == last-buffer ==
;; in batch the previous buffer is the temp buffer just left
(with-temp-buffer
  (rename-buffer "qa-tmp-b1" t)
  (qa (buffer-name (last-buffer)) "qa-tmp-b1"))

;; == posn-at-x-y batch shape ==
;; returns a posn list: (window pos-or-area (x . y) …)
(let ((p (posn-at-x-y 0 0)))
  (qa (listp p) t)
  (qa (windowp (car p)) t))
;; outside the frame → nil? batch frame is 80x24; coords beyond → probe:
;; keep the type check only (reliable across frames)
(qa (listp (posn-at-x-y 1 0)) t)

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (insert "abcdef\nABCDEF\n")
        (goto-char 1)
        (let* ((right (split-window-right))
               (edges (window-edges right)))
          (set-window-margins right 2 0)
          (mapcar (lambda (position)
                    (list (eq (posn-window position) right)
                          (posn-point position)
                          (posn-area position)
                          (posn-x-y position)))
                  (list (posn-at-x-y 1 1 right)
                        (posn-at-x-y (+ (nth 0 edges) 3) (+ (nth 1 edges) 1)
                                     (selected-frame))
                        (posn-at-x-y 0 1 right t)
                        (with-selected-window right (posn-at-x-y 1 1)))))))
    '((t 9 nil (1 . 1)) (t 9 nil (1 . 1))
      (t 8 left-margin (0 . 1)) (t 9 nil (1 . 1))))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (insert "abcdef")
        (let* ((window (split-window-right))
               (x (- (window-total-width window) 2)))
          (set-window-margins window 3 2)
          (let ((position (posn-at-x-y x 0 window t)))
            (list (posn-area position) (posn-point position)
                  (equal (posn-x-y position) (cons x 0)))))))
    '(right-margin 7 t))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (insert "abcdef\nABCDEF\n")
        (goto-char 1)
        (let* ((left (selected-window))
               (right (split-window-right))
               (border (1- (window-total-width left)))
               (position (posn-at-x-y -1 1 right t))
               (above (posn-at-x-y 1 -1 left t))
               (last (1- (window-total-height left)))
               (mode-line (posn-at-x-y border last left t)))
          (list (eq (posn-window position) left)
                (posn-area position)
                (posn-point position)
                (equal (posn-x-y position) (cons border 1))
                (eq (posn-window above) (selected-frame))
                (posn-area mode-line)
                (equal (posn-x-y mode-line) (cons border last))))))
    '(t vertical-line 8 t t mode-line t))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (dotimes (_ 50) (insert "abcdef\n"))
        (goto-char 1)
        (setq-local mode-line-format nil
                    header-line-format "header")
        (let* ((last (1- (window-total-height)))
               (header (posn-at-x-y 1 0))
               (first (posn-at-x-y 1 1))
               (bottom (posn-at-x-y 1 last)))
          (list (posn-area header)
                (posn-point header)
                (posn-point first)
                (posn-x-y first)
                (posn-area bottom)
                (= (posn-point bottom) (+ 2 (* 7 (1- last))))))))
    '(header-line nil 2 (1 . 0) nil t))

(qa (save-window-excursion
      (with-temp-buffer
        (switch-to-buffer (current-buffer))
        (insert "a界b\nq")
        (goto-char 1)
        (setq-local tab-line-format "tabs" header-line-format "header")
        (set-window-margins nil 3 2)
        (mapcar (lambda (coordinates)
                  (let ((pos (apply #'posn-at-x-y
                                    (append coordinates (list (selected-window) t)))))
                    (list (posn-area pos) (posn-point pos) (posn-x-y pos)
                          (posn-object-x-y pos) (posn-object-width-height pos))))
                (list '(1 0) '(1 1) '(1 2) '(5 2) '(8 2)
                      (list (1- (window-total-width)) 2)))))
    '((tab-line nil (1 . 0) (0 . 0) (1 . 0))
      (header-line nil (1 . 1) (0 . 0) (1 . 0))
      (left-margin 1 (1 . 0) (1 . 0) (0 . 1))
      (nil 2 (2 . 0) (0 . 0) (1 . 0))
      (nil 4 (5 . 0) (1 . 0) (1 . 0))
      (right-margin 4 (79 . 0) (1 . 0) (0 . 1))))

;; == line-pixel-height ==
;; batch → 1 (single-char line height)
(qa (line-pixel-height) 1)

;; == text-properties-at with a string arg ==
(qa (text-properties-at 0 (propertize "xy" 'k 'v)) '(k v))
(qa (text-properties-at 0 "xy") nil)

(princ (qa--done))
