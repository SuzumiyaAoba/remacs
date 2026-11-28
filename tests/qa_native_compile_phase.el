;;; -*- lexical-binding: t; -*-
(require 'comp)

(defvar qa-native-phase-trace nil)
(defvar qa-native-phase-failure nil)
(defun qa-native-phase-record (phase)
  (push (list phase comp-native-compiling) qa-native-phase-trace))

(let* ((directory (make-temp-file "qa-native-compilation-phase-" t))
       (source (expand-file-name "phase.el" directory))
       (output (expand-file-name "phase.eln" directory))
       (comp-running-batch-compilation t))
  (unwind-protect
      (progn
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  "(eval-when-compile (qa-native-phase-record 'compile-only))\n"
                  "(eval-and-compile (qa-native-phase-record 'both))\n"
                  "(defun qa-native-phase-output () 42)\n"))
        (setq qa-native-phase-trace nil)
        (native-compile source output)
        (qa (nreverse qa-native-phase-trace) '((compile-only t) (both t)))
        (qa comp-native-compiling nil)

        (setq qa-native-phase-trace nil)
        (native-elisp-load output)
        (qa (list qa-native-phase-trace (qa-native-phase-output)) '(((both nil)) 42))

        (setq qa-native-phase-trace nil)
        (byte-compile-file source)
        (qa (nreverse qa-native-phase-trace) '((compile-only nil) (both nil)))

        (setq qa-native-phase-trace nil)
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  "(eval-when-compile (qa-native-phase-record 'failure)\n"
                  "  (error \"Intentional compile-time error\"))\n"))
        (setq qa-native-phase-failure
              (condition-case failure
                  (progn (native-compile source output) nil)
                (error (car failure))))
        (qa qa-native-phase-failure 'error)
        (qa (list qa-native-phase-trace comp-native-compiling) '(((failure t)) nil)))
    (delete-directory directory t)))

(princ (qa--done))
