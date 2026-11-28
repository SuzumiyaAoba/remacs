;;; -*- lexical-binding: t; -*-
(qa-err-data (char-after (make-marker)) 'error '("Marker does not point anywhere"))
(qa-err-data (char-before (make-marker)) 'error '("Marker does not point anywhere"))
(qa-err-data (with-temp-buffer (insert "abc") (char-after (make-marker)))
             'error '("Marker does not point anywhere"))
(qa-err-data (with-temp-buffer (insert "abc") (char-before (make-marker)))
             'error '("Marker does not point anywhere"))
(qa-err-data (with-temp-buffer
              (insert "abc") (let ((marker (copy-marker 2)))
                (set-marker marker nil) (char-after marker)))
             'error '("Marker does not point anywhere"))
(qa-err-data (with-temp-buffer
              (insert "abc") (let ((marker (copy-marker 2)))
                (set-marker marker nil) (char-before marker)))
             'error '("Marker does not point anywhere"))
(qa (with-temp-buffer
      (insert "abc")
      (list (char-after (copy-marker 2)) (char-before (copy-marker 2))
            (char-after (point-max-marker)) (char-before (point-min-marker)))) '(98 97 nil nil))
(qa (let ((buffer (generate-new-buffer " *qa135-source*")) marker)
      (unwind-protect
          (progn
            (with-current-buffer buffer (insert "XYZ") (setq marker (copy-marker 2)))
            (with-temp-buffer (insert "abc") (list (char-after marker) (char-before marker))))
        (kill-buffer buffer))) '(98 97))
(qa (let ((source (generate-new-buffer " *qa-multibyte-marker-source*")))
      (unwind-protect
          (let ((marker (with-current-buffer source (insert "éxy") (copy-marker 2))))
            (list (with-temp-buffer
                    (insert "ab日ef")
                    (list (char-before marker) (char-after marker) (charset-after marker)))
                  (with-temp-buffer
                    (insert "abcde")
                    (narrow-to-region 3 4)
                    (list (char-before marker) (char-after marker)))))
        (kill-buffer source)))
    (list (list ?b ?日 (char-charset ?日)) '(nil ?c)))
(qa-err-data (let* ((buffer (generate-new-buffer " *qa135-killed*"))
                   (marker (with-current-buffer buffer (point-marker))))
              (kill-buffer buffer) (char-after marker))
             'error '("Marker does not point anywhere"))
(qa-err-data (let* ((buffer (generate-new-buffer " *qa135-killed*"))
                   (marker (with-current-buffer buffer (point-marker))))
              (kill-buffer buffer) (char-before marker))
             'error '("Marker does not point anywhere"))
(qa (with-temp-buffer
      (insert "abcd") (let ((before (copy-marker 1)) (inside (copy-marker 3)) (after (copy-marker 5)))
        (narrow-to-region 2 4)
        (list (char-after before) (char-before before)
              (char-after inside) (char-before inside)
              (char-after after) (char-before after)))) '(nil nil 99 98 nil nil))
(qa-err-data (char-before 'bogus) 'wrong-type-argument '(integer-or-marker-p bogus))
(qa (char-before (ash 1 140)) nil)
(princ (qa--done))
