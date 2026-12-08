;;; -*- lexical-binding: nil; -*-
;; current-column and move-to-column measure display text properties (#473).
(with-temp-buffer
  (insert "abc")
  (put-text-property 1 2 'display "long")
  (goto-char (point-max))
  (qa (current-column) 6)
  (goto-char (point-min))
  (qa (move-to-column 6) 6)
  (qa (point) 4)
  (qa (current-column) 6))
(require 'disp-table)
(qa (with-temp-buffer
      (let ((table (make-display-table)))
        (aset table ?b [?x ?\t ?y])
        (setq-local buffer-display-table table)
        (insert "abc")
        (list (current-column)
              (progn (goto-char 1) (move-to-column 3)) (point))))
    '(10 9 3))

(qa (with-temp-buffer
      (insert "abcdef")
      (let ((overlay (make-overlay 2 5)))
        (overlay-put overlay 'display "XY")
        (list (current-column)
              (progn (goto-char 1) (move-to-column 2)) (point)
              (progn (overlay-put overlay 'invisible t) (goto-char 1) (move-to-column 1))
              (point))))
    '(5 3 5 1 5))

(princ (qa--done))
