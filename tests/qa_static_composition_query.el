;;; qa_static_composition_query.el --- Static composition queries -*- lexical-binding: t -*-

(require 'composite)

(qa (with-temp-buffer
      (insert "abcdefg")
      (set-buffer-modified-p nil)
      (compose-region 5 2)
      (let ((property (get-text-property 2 'composition)))
        (list (buffer-modified-p)
              (copy-tree property)
              (find-composition 1 2)
              (find-composition 1 3)
              (find-composition 3 nil nil t)
              (find-composition 5)
              (find-composition 5 4 nil t)
              (find-composition 7 5)
              (integerp (car property))
              (cdr property))))
    '(nil ((3)) nil (2 5 t) (2 5 [98 99 100] t nil 1) nil
      (2 5 [98 99 100] t nil 1) nil t (3 [98 99 100])))

(qa (with-temp-buffer
      (insert "abcdefg")
      (compose-region 2 5 ?Z #'ignore)
      (find-composition 2 nil nil t))
    '(2 5 [90] t ignore 1))

(qa (with-temp-buffer
      (let ((first (compose-string (copy-sequence "abcdefg") 1 4 "漢X" #'ignore))
            (second (compose-string (copy-sequence "abcdefg") 1 4 "漢X")))
        (list (find-composition 0 2 first)
              (find-composition 1 nil first t)
              (find-composition 3 nil second t)
              (eq (car (get-text-property 1 'composition first))
                  (car (get-text-property 1 'composition second))))))
    '(nil (1 4 [28450 88] t ignore 2) (1 4 [28450 88] t nil 2) t))

(qa (let ((text (compose-string (copy-sequence "abcdefg") 1 4 (list ?a '(br . bl) ?b))))
      (find-composition 1 nil text t))
    '(1 4 [97 (br . bl) 98] nil nil 2))

(qa (let ((text (copy-sequence "abcde")))
      (put-text-property 1 4 'composition '((2 . 65)) text)
      (list (find-composition 1 nil text)
            (find-composition 2 nil text t)
            (find-composition 4 nil text t)))
    '((1 4 nil) (1 4 nil) nil))

(qa (with-temp-buffer
      (setq-local truncate-partial-width-windows nil)
      (insert "abcdefghij\nmnopqrstuvw\nEND")
      (compose-region 3 6 "漢X")
      (list (compute-motion 1 '(0 . 0) 4 '(0 . 99) 6 nil nil)
            (compute-motion 1 '(0 . 0) 6 '(0 . 99) 6 nil nil)
            (compute-motion 4 '(0 . 0) 6 '(0 . 99) 6 nil nil)))
    '((3 2 0 2 nil) (6 4 0 4 nil) (6 2 0 2 nil)))

(qa (save-window-excursion
      (let ((window (split-window (selected-window) -12 'right)))
        (with-temp-buffer
          (setq-local truncate-partial-width-windows nil)
          (insert "abcdefghij\nmnopqrstuvw\nEND")
          (compose-region 9 14 "漢X")
          (goto-char (point-min))
          (list (vertical-motion 1 window) (point)))))
    '(1 15))

(qa (with-temp-buffer
      (setq-local truncate-partial-width-windows nil)
      (insert "aあがb漢c\nabcdefg\nEND")
      (goto-char 6)
      (string-match "a" "zac")
      (clear-composition-cache)
      (unwind-protect
          (let ((calls nil))
            (setq-local auto-composition-function
                        (lambda (function from to font string direction)
                          (push (list from to (framep font)) calls)
                          (goto-char (point-max))
                          (string-match "b" "bb")
                          (auto-compose-chars function from to font string direction)))
            (list (compute-motion 1 '(0 . 0) 5 '(0 . 99) 6 nil nil)
                  (compute-motion 1 '(0 . 0) 8 '(0 . 99) 6 nil nil)
                  (nreverse calls) (point) (match-data t)))
        (clear-composition-cache)))
    '((5 1 1 1 nil) (8 5 1 5 nil) ((3 5 t)) 6 (1 2)))

(qa (with-temp-buffer
      (setq-local truncate-partial-width-windows nil auto-composition-mode t)
      (insert "abcdefghXYZ\nEND")
      (setq-local composition-function-table
                  (make-char-table 'composition-function-table nil))
      (aset composition-function-table ?X
            '(["abcdefghX" 8 compose-gstring-for-graphic]))
      (clear-composition-cache)
      (unwind-protect
          (let ((calls nil))
            (setq-local auto-composition-function
                        (lambda (function from to font string direction)
                          (push (list from to (framep font)) calls)
                          (auto-compose-chars function from to font string direction)))
            (list (compute-motion 1 '(0 . 0) (point-max) '(0 . 99) 5 nil nil)
                  (nreverse calls)))
        (clear-composition-cache)))
    '((16 3 3 2 nil) ((1 10 t))))

(princ (qa--done)) (terpri)
