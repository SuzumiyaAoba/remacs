;;; Load cached native libraries through the normal Lisp loader. -*- lexical-binding: nil; -*-
(when (native-comp-available-p)
  (let* ((dir (make-temp-file "qa-eln-load-" t))
         (source (expand-file-name "qa-cached-library.el" dir))
         (bytecode (concat source "c"))
         (cache (expand-file-name "cache" dir))
         (native-comp-eln-load-path (list cache))
         (native-comp-jit-compilation nil)
         (load-path (cons dir load-path))
         output)
    (unwind-protect
        (progn
          (with-temp-file source
            (insert ";;; -*- lexical-binding: t; -*-\n"
                    "(defvar qa-cached-files nil)\n"
                    "(setq qa-cached-files (list load-file-name load-true-file-name load-in-progress))\n"
                    "(defun qa-cached-result () 42)\n"
                    "(provide 'qa-cached-library)\n"))
          (byte-compile-file source)
          (setq output (native-compile source))
          (let ((user-init-file t)
                (after-load-functions (list (lambda (file) (setq qa-cached-after file)))))
            (qa (require 'qa-cached-library) 'qa-cached-library)
            (qa (native-comp-function-p (symbol-function 'qa-cached-result)) t)
            (qa (qa-cached-result) 42)
            (qa qa-cached-files (list bytecode output t))
            (qa qa-cached-after bytecode)
            (qa user-init-file output)
            (qa (gethash (file-name-nondirectory output) comp-eln-to-el-h) source)
            (qa (symbol-file 'qa-cached-result 'defun) bytecode))
          (load bytecode nil t)
          (qa (byte-code-function-p (symbol-function 'qa-cached-result)) t)
          (qa (gethash bytecode comp-no-native-file-h) t)
          (let ((load-no-native t))
            (load "qa-cached-library" nil t)
            (qa (byte-code-function-p (symbol-function 'qa-cached-result)) t)
            (load output nil t)
            (qa (native-comp-function-p (symbol-function 'qa-cached-result)) t))
          ;; An older cached unit cannot replace newer byte-code.
          (set-file-times bytecode (seconds-to-time 100))
          (set-file-times output (seconds-to-time 50))
          (let ((text-quoting-style 'straight)
                (start (with-current-buffer "*Messages*" (point-max))))
            (load "qa-cached-library" nil t)
            ;; Batch Fload diagnostics are emitted on stderr.
            (qa (with-current-buffer "*Messages*"
                  (save-excursion
                    (goto-char start)
                    (not (null (search-forward
                                (format "Source file '%s' newer than byte-compiled file; using older file" source)
                                nil t))))) nil))
          (qa (byte-code-function-p (symbol-function 'qa-cached-result)) t)
          (qa (gethash bytecode comp-no-native-file-h) nil)
          (let ((force-load-messages t)
                (start (with-current-buffer "*Messages*" (point-max))))
            (load "qa-cached-library" nil t)
            (qa (with-current-buffer "*Messages*"
                  (save-excursion
                    (goto-char start)
                    (not (null (search-forward
                                "Loading qa-cached-library (compiled; note, source file is newer)..."
                                nil t))))) nil))
          ;; Only the final search directory has a preloaded fallback.
          (let* ((preloaded (expand-file-name "preloaded/" (file-name-directory output)))
                 (installed (expand-file-name (file-name-nondirectory output) preloaded)))
            (make-directory preloaded t)
            (rename-file output installed)
            (set-file-times installed (seconds-to-time 100))
            (let ((native-comp-eln-load-path (list cache (expand-file-name "empty" dir))))
              (load "qa-cached-library" nil t)
              (qa (byte-code-function-p (symbol-function 'qa-cached-result)) t))
            (load "qa-cached-library" nil t)
            (qa qa-cached-files (list bytecode installed t))
            (qa (native-comp-function-p (symbol-function 'qa-cached-result)) t)
            (when (executable-find "gzip")
              ;; A distribution may keep the source only in compressed form.
              (unless (zerop (call-process "gzip" nil nil nil source))
                (error "Could not compress fixture"))
              (load "qa-cached-library" nil t)
              (qa (gethash (file-name-nondirectory output) comp-eln-to-el-h) (concat source ".gz"))
              (qa qa-cached-files (list bytecode installed t))
              (qa (native-comp-function-p (symbol-function 'qa-cached-result)) t))))
      (delete-directory dir t))))
(princ (qa--done))
