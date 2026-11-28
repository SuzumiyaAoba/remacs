;;; qa_compute_motion.el --- Character-cell motion -*- lexical-binding: t; -*-

(require 'disp-table)

(qa
 (with-temp-buffer
   (setq-local truncate-partial-width-windows nil)
   (insert "ABCDEFGHIJKLM\nword abcdefgh\nEND")
   (list (compute-motion 1 '(0 . 0) 8 '(0 . 1) 5 nil nil)
         (compute-motion 1 '(2 . 3) 8 '(3 . 4) 5 nil nil)
         (compute-motion (copy-marker 1) '(1 . 2) 8 '(3 . 4) 7 '(0 . 3) nil)
         (compute-motion 3 '(2 . 7) 5 nil nil nil nil)
         (compute-motion 1 '(-2 . 0) 9 '(0 . 3) 5 '(3 . 1) nil)))
 '((6 0 1 5 t) (7 3 4 2 nil) (8 1 3 1 nil) (5 4 7 4 nil) (9 5 0 5 nil)))

(qa
 (with-temp-buffer
   (setq-local truncate-partial-width-windows nil tab-width 8)
   (insert "abcd\t12\t8\nEND")
   (list (compute-motion 1 '(0 . 0) 5 '(0 . 100) 5 nil nil)
         (compute-motion 1 '(0 . 0) 8 '(0 . 100) 5 nil nil)
         (compute-motion 1 '(0 . 0) 8 '(0 . 1) 5 nil nil)))
 '((5 4 0 4 t) (8 0 2 5 t) (6 3 1 4 t)))

(qa
 (save-window-excursion
   (let ((window (split-window (selected-window) -14 'right)))
     (with-temp-buffer
       (setq-local truncate-partial-width-windows nil tab-width 8)
       (insert "abcd\t12\t8\nEND")
       (mapcar (lambda (step)
                 (goto-char (point-min))
                 (list (vertical-motion step window 'ignored) (point)))
               '(1 2 (3 . 1))))))
 '((1 9) (2 11) (1 9)))

(qa
 (save-window-excursion
   (let ((window (split-window (selected-window) -14 'right)))
     (with-temp-buffer
       (setq-local truncate-partial-width-windows nil buffer-invisibility-spec t)
       (insert "aBCDEFG\nABCDEFG\nEND")
       (put-text-property 3 11 'invisible t)
       (goto-char (point-min))
       (list (compute-motion 1 '(0 . 0) 8 '(0 . 100) 5 nil window)
             (vertical-motion 1 window)
             (point)))))
 '((8 2 0 1 nil) 1 17))

(qa
 (with-temp-buffer
   (insert "hideABCvisible")
   (narrow-to-region 5 8)
   (mapcar (lambda (arguments)
             (condition-case failure
                 (apply #'compute-motion arguments)
               (error failure)))
           '((4 (0 . 0) 8 nil nil nil nil)
             (5 (0 . 0) 9 nil nil nil nil)
             (5 (0 . 0) 8 nil nil (-1 . 0) nil)
             (5 (0 . 0) 8 nil nil (0 . -1) nil))))
 '((args-out-of-range 4 5 8) (args-out-of-range 9 5 8)
   (args-out-of-range -1 0) (args-out-of-range 0 -1)))

(qa
 (condition-case failure
     (compute-motion (make-marker) '(0 . 0) 1 nil nil nil nil)
   (error failure))
 '(error "Marker does not point anywhere"))

(qa
 (save-window-excursion
   (let ((window (split-window (selected-window) -12 'right))
         (table (make-display-table)))
     (with-temp-buffer
       (setq-local truncate-partial-width-windows nil tab-width 4)
       (insert "abcdefghi\tABCDEFGHIJK漢字\nEND")
       (aset table ?a [?1 ?2 ?3])
       (aset table ?b [])
       (set-window-display-table window table)
       (list (compute-motion 1 '(0 . 0) 4 '(0 . 99) 11 nil window)
             (compute-motion 1 '(0 . 0) 13 '(0 . 99) 11 nil window)))))
 '((4 4 0 4 nil) (13 3 1 3 nil)))

(qa
 (with-temp-buffer
   (setq-local truncate-partial-width-windows nil tab-width 4)
   (insert "abcdefghi\tABCDEFGHIJK漢字\nEND")
   (let ((first (make-overlay 1 4)) (second (make-overlay 4 15)))
     (overlay-put first 'before-string "s>")
     (overlay-put first 'after-string "<e")
     (overlay-put second 'before-string "+")
     (overlay-put second 'after-string "++")
     (list (compute-motion 1 '(0 . 0) 4 '(0 . 99) 11 nil nil)
           (compute-motion 1 '(0 . 0) 13 '(4 . 1) 11 nil nil))))
 '((4 8 0 8 nil) (11 5 1 3 nil)))

(qa
 (with-temp-buffer
   (setq-local truncate-partial-width-windows nil ctl-arrow t)
   (insert (unibyte-string 65 1 9 127 128 160 255 10 66 3 67))
   (mapcar (lambda (pos)
             (compute-motion 1 '(0 . 0) pos '(0 . 20) 6 nil nil))
           '(5 6 7 8)))
 '((5 0 2 4 t) (6 0 3 4 t) (7 0 4 4 t) (8 4 4 4 nil)))

(princ (qa--done))
