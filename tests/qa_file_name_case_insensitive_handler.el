;;; -*- lexical-binding: nil; -*-

(defun qa-case-expand-handler (_operation path _directory)
  (concat "/qa-case-volume/" path))
(put 'qa-case-expand-handler 'operations '(expand-file-name))

(defun qa-case-volume-handler (operation filename)
  (list operation filename))
(put 'qa-case-volume-handler 'operations '(file-name-case-insensitive-p))

(defun qa-case-unexpanded-handler (&rest _args)
  'unexpanded)

(qa (let ((file-name-handler-alist
           '(("^qa-case:" . qa-case-expand-handler)
             ("^qa-case:" . qa-case-unexpanded-handler)
             ("^/qa-case-volume/" . qa-case-volume-handler))))
      (file-name-case-insensitive-p "qa-case:item"))
    '(file-name-case-insensitive-p "/qa-case-volume/qa-case:item"))

(qa (let ((file-name-handler-alist
           '(("^/qa-case-volume/" . qa-case-volume-handler))))
      (file-name-case-insensitive-p "/qa-case-volume/item"))
    '(file-name-case-insensitive-p "/qa-case-volume/item"))

(princ (qa--done))
