;;; -*- lexical-binding: nil; -*-
;; file-relative-name uses handler-aware expand-file-name (#452).
(qa (let ((default-directory "/base/")
       (file-name-handler-alist
        (cons (cons "\\`magic:"
                    (lambda (operation _name &optional _directory)
                      (when (eq operation 'expand-file-name)
                        "/base/target")))
              file-name-handler-alist)))
      (file-relative-name "magic:file" "/base/"))
    "target")
(qa
 (let ((file-name-handler-alist
        (list (cons "^/mock:"
                    (lambda (operation name &rest _)
                      (if (eq operation 'file-remote-p)
                          (substring name 0 8)
                        name))))))
   (list (file-relative-name "/mock:a:/project/main" "/mock:b:/project/")
         (file-relative-name "/mock:a:/project/main" "/mock:a:/project/")))
 '("/mock:a:/project/main" "main"))

(qa
 (let* ((default-directory "/a/")
        (absolute (unibyte-string 47 97 47 255))
        (relative (unibyte-string 255)))
   (mapcar (lambda (arguments)
             (let ((name (apply #'file-relative-name arguments)))
               (list (multibyte-string-p name) (string-to-list name))))
           (list (list absolute "/a") (list absolute "/b")
                 (list relative "/a"))))
 '((nil (255)) (nil (46 46 47 97 47 255)) (nil (255))))

(qa
 (let ((file-name-coding-system 'iso-latin-1))
   (mapcar (lambda (parts)
             (let ((path (apply #'expand-file-name parts)))
               (list (multibyte-string-p path) (string-to-list path))))
           (list (list (unibyte-string 255) "/é")
                 (list "é" (unibyte-string 47 255))
                 (list (unibyte-string 255 47 46 46 47 120) "/é")
                 (list "é/../x" "/a"))))
 '((nil (47 195 169 47 255))
   (nil (47 255 47 195 169))
   (nil (47 195 169 47 120))
   (t (47 97 47 120))))

(princ (qa--done))
