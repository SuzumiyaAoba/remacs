//! Exercises the `remacs` binary's CLI surface: argument parsing,
//! batch/eval/script modes, error reporting, and exit codes.
use std::io::Write;
use std::process::{Command, Stdio};

fn remacs(args: &[&str], stdin: &str) -> (String, String, i32) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_remacs"));
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn remacs");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn external_debugging_output_emits_high_mule_bytes() {
    let output = Command::new(env!("CARGO_BIN_EXE_remacs"))
        .args(["-Q", "--batch", "--eval", "(external-debugging-output #x110000)"])
        .output()
        .expect("run remacs");
    assert!(output.status.success());
    assert_eq!(output.stderr, [0xF4, 0x90, 0x80, 0x80]);
}

#[test]
fn string_reverse_is_void_until_subrx_installs_the_real_alias() {
    let code = "(let ((before (list (featurep 'subr-x) (fboundp 'string-reverse) \
        (symbol-plist 'string-reverse) \
        (mapcar (lambda (sym) (autoloadp (symbol-function sym))) \
          '(string-pixel-width string-fill)))) \
        (call (condition-case e (string-reverse [a b]) (error (car e))))) \
        (require 'subr-x) \
        (prin1 (list before call (featurep 'subr-x) \
          (symbol-function 'string-reverse) (string-reverse [a b]))))";
    for source in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_remacs"));
        command.args(["-Q", "--batch", "--eval", code]);
        if source {
            command.env("REMACS_NO_ELC", "1");
        } else {
            command.env_remove("REMACS_NO_ELC");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "source={source}: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "((nil nil nil (t t)) void-function t reverse [b a])",
            "source={source}"
        );
    }
}

#[cfg(target_os = "macos")]
fn remacs_before_deadline(args: &[&str]) -> (String, String, i32) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_remacs"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn remacs");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "remacs did not finish: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
#[cfg(target_os = "macos")]
fn huge_process_timeout_is_catchable_and_evaluation_continues() {
    let (out, err, code) = remacs_before_deadline(&["-Q", "--batch", "--eval",
        "(progn (prin1 (condition-case err (accept-process-output nil 1e30) (file-error err))) (terpri) (princ \"AUDIT-DONE\"))"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "(file-error \"Failed select\" \"Invalid argument\")\nAUDIT-DONE"
    );
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
#[cfg(target_os = "macos")]
fn unhandled_huge_process_timeout_is_a_failure_exit() {
    let (out, err, code) = remacs_before_deadline(&[
        "-Q",
        "--batch",
        "--eval",
        "(progn (accept-process-output nil 1e30) (princ \"unreachable\"))",
    ]);
    assert_ne!(code, 0, "{out}\n{err}");
    assert!(!out.contains("unreachable"), "{out}");
    assert!(err.contains("Failed select"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
#[cfg(target_os = "macos")]
fn huge_process_timeout_does_not_reuse_a_child_exit_notification() {
    let (out, err, code) = remacs_before_deadline(&["-Q", "--batch", "--eval",
        "(let ((p (make-pipe-process :name \"timeout-target\" :noquery t :sentinel #'ignore)) \
               (other (make-process :name \"timeout-exit\" :noquery t :connection-type 'pipe :sentinel #'ignore :command '(\"/bin/sh\" \"-c\" \"exit 0\")))) \
          (unwind-protect \
              (progn \
                (let ((deadline (+ (float-time) 3)) done) \
                  (while (and (not done) (< (float-time) deadline)) \
                    (let* ((attrs (process-attributes (process-id other))) (state (cdr (assq 'state attrs)))) \
                      (setq done (or (null attrs) (and (stringp state) (string-prefix-p \"Z\" state))))) \
                    (unless done (thread-yield))) \
                  (unless done (error \"Child did not exit\"))) \
                (prin1 (condition-case err (accept-process-output p 1e30 nil t) (file-error err))) \
                (princ \" AUDIT-DONE\")) \
            (mapc #'delete-process (list p other))))"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "(file-error \"Failed select\" \"Invalid argument\") AUDIT-DONE"
    );
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
fn version_prints_and_exits() {
    let (o, _e, code) = remacs(&["--version"], "");
    assert!(o.contains("remacs"), "version output: {}", o);
    assert_eq!(code, 0);
}

#[test]
fn facemenu_uses_its_compiled_local_bindings() {
    let source = r#"(progn
        (defvar function nil)
        (require 'facemenu)
        (add-variable-watcher 'function (lambda (&rest _) (error "unexpected dynamic binding")))
        (facemenu-add-new-face 'default)
        (princ "face-ready"))"#;
    let (out, err, code) = remacs(&["-Q", "--batch", "--eval", source], "");
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "face-ready");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under tools/guarded_exec.py"]
fn macos_window_renders_and_reaches_the_command_loop() {
    let fixture = FileArgumentFixture::new();
    let (_, stderr, code) = remacs(
        &[
            "-Q",
            "--init-directory",
            fixture.0.to_str().unwrap(),
            "--eval",
            r#"(progn
                 (defun ns-find-file () (interactive)
                   (princ "unexpected launch document" #'external-debugging-output)
                   (kill-emacs 24))
                 (run-at-time 0.2 nil
                   (lambda ()
                     (princ (list 'native-frame-ready window-system (display-graphic-p))
                            #'external-debugging-output)
                     (kill-emacs 23))))"#,
        ],
        "",
    );
    assert_eq!(code, 23, "{stderr}");
    assert!(stderr.contains("(native-frame-ready ns t)"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under a descendant-aware guard"]
fn macos_window_redisplays_synchronous_output_before_the_child_exits() {
    let fixture = FileArgumentFixture::new();
    let script = fixture.0.join("display.el");
    std::fs::write(
        &script,
        r#";;; -*- lexical-binding: t; -*-
      (defun remacs-test-sync-display ()
        (set-buffer (window-buffer))
        (erase-buffer)
        (let* ((gate (expand-file-name "gate" user-emacs-directory))
               (displayed nil)
               (coding-system-for-read 'utf-8-unix)
               (pre-redisplay-function
                (lambda (_windows)
                  (when (and (not displayed) (equal (buffer-string) "partial\n"))
                    (setq displayed t)
                    (write-region "" nil gate nil 'silent))))
               (status
                (call-process "/bin/sh" nil t t "-c"
                              (concat "printf 'partial\n'; n=0; "
                                      "while [ ! -f \"$1\" ]; do [ \"$n\" -lt 80 ] || exit 9; "
                                      "n=$((n+1)); sleep 0.05; done; printf 'done\n'")
                              "child" gate)))
          (prin1 (list window-system (display-graphic-p) displayed status (buffer-string))
                 #'external-debugging-output))
        (kill-emacs 0))
      (run-at-time 0.1 nil #'remacs-test-sync-display)
"#,
    )
    .unwrap();
    let (_, stderr, code) = remacs(
        &[
            "-Q",
            "--init-directory",
            fixture.0.to_str().unwrap(),
            "-l",
            script.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.contains("(ns t t 0 \"partial\ndone\n\")"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under tools/guarded_exec.py"]
fn macos_explicit_redisplay_runs_the_hook_and_skips_macro_execution() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"
(progn
  (defvar remacs-test-redisplay-calls 0)
  (defvar remacs-test-window-state-changed nil)
  (defvar remacs-test-nested-redisplay nil)
  (defun remacs-test-record-window-change ()
    (setq remacs-test-window-state-changed t))
  (defun remacs-test-count-redisplay (window)
    (when (eq window (selected-window))
      (setq remacs-test-redisplay-calls (1+ remacs-test-redisplay-calls))
      (when (= remacs-test-redisplay-calls 1)
        (setq remacs-test-nested-redisplay (redisplay)))))
  (defun remacs-test-explicit-redisplay ()
    (condition-case err
        (let ((pre-redisplay-functions '(remacs-test-count-redisplay))
              (window-state-change-hook '(remacs-test-record-window-change))
              (message-log-max nil))
          (switch-to-buffer (get-buffer-create " Redisplay Fixture"))
          (insert "visible redisplay\n")
          (split-window-below)
          (message "Redisplay fixture echo")
          (let* ((normal (redisplay t))
                 (calls remacs-test-redisplay-calls)
                 (changed remacs-test-window-state-changed)
                 (echo (current-message))
                 (inhibited (let ((inhibit-redisplay t)) (redisplay)))
                 (inhibited-calls remacs-test-redisplay-calls)
                 (macro (let ((executing-kbd-macro "x")) (redisplay t)))
                 (state (list normal remacs-test-nested-redisplay (= calls 1)
                              changed (equal echo "Redisplay fixture echo")
                              inhibited (= calls inhibited-calls)
                              macro (= calls remacs-test-redisplay-calls)))
                 (ok (equal state '(t t t t t t t nil t))))
            (prin1 state #'external-debugging-output)
            (when ok
              (princ "native-explicit-redisplay-ok" #'external-debugging-output))
            (kill-emacs (if ok 42 43))))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook
            (lambda () (run-at-time 0.2 nil #'remacs-test-explicit-redisplay))))
"#;
    let (_, stderr, code) = remacs(
        &[
            "-Q",
            "--init-directory",
            fixture.0.to_str().unwrap(),
            "--eval",
            expression,
        ],
        "",
    );
    assert_eq!(code, 42, "{stderr}");
    assert!(stderr.contains("native-explicit-redisplay-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under tools/guarded_exec.py"]
fn macos_window_runs_setup_once_on_ordinary_startup() {
    let fixture = FileArgumentFixture::new();
    std::fs::write(
        fixture.0.join("early-init.el"),
        ";;; -*- lexical-binding: t; -*-\n(startup-redirect-eln-cache \"初期 cache\")\n",
    )
    .unwrap();
    std::fs::write(
        fixture.0.join("init.el"),
        r#";;; -*- lexical-binding: t; -*-
           (defvar remacs-test-window-setups 0)
           (add-hook 'window-setup-hook
                     (lambda ()
                       (setq remacs-test-window-setups (1+ remacs-test-window-setups))
                       (run-at-time 0.2 nil
                         (lambda ()
                           (princ (list 'native-setup window-system
                                        (display-graphic-p) remacs-test-window-setups
                                        (file-name-nondirectory early-init-file)
                                        (equal (car native-comp-eln-load-path)
                                               (expand-file-name "初期 cache/" user-emacs-directory))
                                        blink-cursor-mode tool-bar-mode
                                        (frame-parameter nil 'tool-bar-lines)
                                        (frame-parameter nil 'vertical-scroll-bars))
                                  #'external-debugging-output)
                           (kill-emacs 21)))))
"#,
    )
    .unwrap();
    let (_, stderr, code) = remacs(&["--init-directory", fixture.0.to_str().unwrap()], "");
    assert_eq!(code, 21, "{stderr}");
    assert!(stderr.contains("(native-setup ns t 1 early-init.el t t t 1 right)"), "{stderr}");
    let (_, stderr, code) = remacs(
        &["--no-blinking-cursor", "--init-directory", fixture.0.to_str().unwrap()], "",
    );
    assert_eq!(code, 21, "{stderr}");
    assert!(stderr.contains("(native-setup ns t 1 early-init.el t nil t 1 right)"), "{stderr}");
    let init_file = fixture.0.join("init.el");
    let source = std::fs::read_to_string(&init_file).unwrap();
    std::fs::write(
        init_file,
        source.replacen(
            ";;; -*- lexical-binding: t; -*-\n",
            ";;; -*- lexical-binding: t; -*-\n\
             (blink-cursor-mode -1)\n(tool-bar-mode -1)\n\
             (set-frame-parameter nil 'vertical-scroll-bars nil)\n",
            1,
        ),
    ).unwrap();
    let (_, stderr, code) = remacs(&["--init-directory", fixture.0.to_str().unwrap()], "");
    assert_eq!(code, 21, "{stderr}");
    assert!(stderr.contains("(native-setup ns t 1 early-init.el t nil nil 0 nil)"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "measures the first AppKit frame; run under a descendant-aware guard"]
fn macos_initial_frame_preserves_requested_text_dimensions() {
    let fixture = FileArgumentFixture::new();
    std::fs::write(
        fixture.0.join("early-init.el"),
        ";;; -*- lexical-binding: t; -*-\n\
         (setq initial-frame-alist '((width . 65) (height . 23) (internal-border-width . 5)))\n",
    ).unwrap();
    let expression = r#"(progn
      (defun qa-primary-dimensions ()
        (list (frame-width) (frame-height) (frame-native-width) (frame-native-height)
              (frame-char-width) (frame-char-height)
              (frame-internal-border-width) (frame-scroll-bar-width)))
      (defun qa-primary-report (deadline)
        (let* ((geometry (frame-parameter nil 'remacs--frame-geometry))
               (native-width (cadr (assq 'outer-size geometry))))
          (cond
           ((equal native-width qa-primary-width)
            (prin1 (list qa-primary-before (qa-primary-dimensions)) #'external-debugging-output)
            (kill-emacs 42))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-primary-report deadline))
           (t
            (prin1 (list qa-primary-before (qa-primary-dimensions) geometry)
                   #'external-debugging-output)
            (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (setq qa-primary-before (qa-primary-dimensions))
          (run-at-time 0.1 nil #'qa-primary-report (+ (float-time) 16)))))"#;
    let cases: &[(&[&str], i32, &str)] = &[
        (&["-Q"], 595, "(80 36 595 508 7 14 2 15)"),
        (&["-Q", "--basic-display"], 580, "(80 36 580 508 7 14 2 0)"),
        (&["-Q", "--geometry=73x29+45+50", "--font=Menlo-16", "--internal-border=7"],
         775, "(73 29 775 565 10 19 7 15)"),
        (&["--no-site-file"], 496, "(65 23 496 332 7 14 5 15)"),
        (&["-Q", "--geometry=4x3+45+50"], 74, "(5 5 74 74 7 14 2 15)"),
    ];
    for (options, width, dimensions) in cases {
        let set_width = format!("(setq qa-primary-width {width})");
        let mut args = options.to_vec();
        args.extend(["--init-directory", fixture.0.to_str().unwrap(),
                     "--eval", &set_width, "--eval", expression]);
        let (_, stderr, status) = remacs_before_deadline(&args);
        assert_eq!(status, 42, "{options:?}: {stderr}");
        assert!(stderr.contains(&format!("({dimensions} {dimensions})")), "{options:?}: {stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "resizes an AppKit window; run under a descendant-aware guard"]
fn macos_frame_resizing_preserves_text_units_and_decorations() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-resize-state ()
        (list (frame-width) (frame-height)
              (frame-native-width) (frame-native-height)
              (frame-text-width) (frame-text-height)))
      (defun qa-realized-dimensions ()
        (let* ((geometry (frame-parameter nil 'remacs--frame-geometry))
               (size (cdr (assq 'outer-size geometry)))
               (title (cdr (assq 'title-bar-size geometry)))
               (tools (cdr (assq 'tool-bar-size geometry))))
          (when (and (consp size) (consp title) (consp tools))
            (list (car size) (- (cdr size) (cdr title) (cdr tools))))))
      (defun qa-resize-next (steps deadline)
        (let* ((expected (caar steps))
               (actual (qa-resize-state))
               (physical (qa-realized-dimensions)))
          (cond
           ((and (equal actual expected) (equal physical (nthcdr 2 (butlast expected 2))))
            (if (cdr steps)
                (progn (eval (cadr (cadr steps)) t)
                       (run-at-time 0.1 nil #'qa-resize-next (cdr steps) (+ (float-time) 10)))
              (let ((range-error
                     (condition-case error
                         (progn (set-frame-width nil (ash 1 35)) nil)
                       (args-out-of-range (cdr error)))))
                (prin1 (list 'native-resize-ok range-error) #'external-debugging-output)
                (kill-emacs 42))))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-resize-next steps deadline))
           (t
            (prin1 (list 'unexpected-resize expected actual physical) #'external-debugging-output)
            (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time
           0.1 nil #'qa-resize-next
           '(((80 36 595 508 560 504))
             ((65 25 490 354 455 350) (set-frame-size nil 65 25))
             ((71 25 535 354 500 350) (set-frame-width nil 500 nil t))
             ((71 22 535 319 500 315) (set-frame-height nil 315 nil t))
             ((60 20 455 284 420 280)
              (modify-frame-parameters nil '((width . 60) (height . 20))))
             ((68 17 512 249 477 245)
              (set-frame-size-and-position-pixelwise nil 477 245 60 50)))
           (+ (float-time) 16)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(native-resize-ok (34359738368 -306783378 306783378))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "resizes an AppKit window; run under a descendant-aware guard"]
fn macos_frame_implied_resizing_matches_gnu_emacs() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-frame-size ()
        (let ((root (frame-root-window)))
          (list (frame-native-width) (frame-native-height)
                (frame-width) (frame-height) (frame-char-width) (frame-char-height)
                (frame-text-width) (frame-text-height)
                (window-total-width root) (window-total-height root) (window-body-height root t))))
      (defun qa-realized-size ()
        (let* ((geometry (frame-parameter nil 'remacs--frame-geometry))
               (outer (cdr (assq 'outer-size geometry)))
               (title (cdr (assq 'title-bar-size geometry)))
               (tools (cdr (assq 'tool-bar-size geometry))))
          (when (and (consp outer) (consp title) (consp tools))
            (list (car outer) (- (cdr outer) (cdr title) (cdr tools))))))
      (defun qa-verify-size (steps deadline)
        (let ((expected (caar steps)) (state (qa-frame-size)) (physical (qa-realized-size)))
          (cond
           ((and (equal expected state) (equal physical (list (car expected) (cadr expected))))
            (if (cdr steps)
                (progn (eval (cadr (cadr steps)) t)
                       (run-at-time 0.1 nil #'qa-verify-size (cdr steps) (+ (float-time) 10)))
              (prin1 'implied-resize-ok #'external-debugging-output)
              (kill-emacs 42)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-verify-size steps deadline))
           (t (prin1 (list 'unexpected-size expected state physical) #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.1 nil #'qa-verify-size qa-size-steps (+ (float-time) 16)))))"#;
    let cases = [
        r#"'(((595 508 80 36 7 14 560 504 84 35 476))
             ((835 688 80 36 10 19 800 684 83 35 646) (set-frame-font "Menlo-16"))
             ((833 690 114 49 7 14 798 686 118 48 658) (set-frame-font "Menlo-12" t))
             ((839 696 114 49 7 14 798 686 118 48 658)
              (set-frame-parameter nil 'internal-border-width 5))
             ((824 696 114 49 7 14 798 686 116 48 658)
              (set-frame-parameter nil 'vertical-scroll-bars nil))
             ((816 696 114 49 7 14 798 686 115 48 658)
              (set-frame-parameter nil 'left-fringe 0))
             ((816 696 114 49 7 14 804 692 116 48 664)
              (let ((frame-inhibit-implied-resize '(internal-border-width)))
                (set-frame-parameter nil 'internal-border-width 2))))"#,
        r#"'(((595 508 80 36 7 14 560 504 84 35 476))
             ((835 688 80 36 10 19 800 684 83 35 646)
              (set-face-attribute 'default nil :height 160))
             ((835 688 114 48 7 14 800 684 119 48 651)
              (let ((frame-inhibit-implied-resize t))
                (set-face-attribute 'default nil :height 120))))"#,
    ];
    for steps in cases {
        let steps = format!("(setq qa-size-steps {steps})");
        let (_, stderr, status) = remacs_before_deadline(&[
            "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", &steps,
            "--eval", expression,
        ]);
        assert_eq!(status, 42, "{stderr}");
        assert!(stderr.contains("implied-resize-ok"), "{stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "resizes an AppKit window; run under a descendant-aware guard"]
fn macos_frame_decoration_parameters_use_native_dimensions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-decoration-state ()
        (let ((parameters (frame-parameters)))
          (list (mapcar (lambda (name) (cdr (assq name parameters)))
                        '(internal-border-width left-fringe right-fringe
                          scroll-bar-width scroll-bar-height))
                (frame-native-width) (frame-native-height))))
      (defun qa-decoration-verify (steps deadline)
        (let* ((expected (caar steps)) (state (qa-decoration-state))
               (geometry (frame-parameter nil 'remacs--frame-geometry))
               (outer (cdr (assq 'outer-size geometry)))
               (title (cdr (assq 'title-bar-size geometry)))
               (tools (cdr (assq 'tool-bar-size geometry)))
               (physical (when (and (consp outer) (consp title) (consp tools))
                           (list (car outer) (- (cdr outer) (cdr title) (cdr tools))))))
          (cond
           ((and (equal expected state) (equal physical (cdr expected))
                 (= (frame-text-width) 560) (= (frame-text-height) 504))
            (if (cdr steps)
                (progn (eval (cadr (cadr steps)) t)
                       (run-at-time 0.1 nil #'qa-decoration-verify (cdr steps) (+ (float-time) 10)))
              (prin1 'decoration-parameters-ok #'external-debugging-output)
              (kill-emacs 42)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-decoration-verify steps deadline))
           (t (prin1 (list 'unexpected-decoration expected state physical) #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.1 nil #'qa-decoration-verify
          '((((2 8 8 15 15) 595 508))
            (((0 8 8 15 15) 591 504) (set-frame-parameter nil 'internal-border-width -1))
            (((0 8 8 15 15) 591 504)
             (unless (equal (condition-case err (set-frame-parameter nil 'internal-border-width "2")
                              (wrong-type-argument err))
                            '(wrong-type-argument integerp "2"))
               (kill-emacs 43)))
            (((5 8 8 15 15) 601 514) (set-frame-parameter nil 'internal-border-width 5))
            (((5 6 8 15 15) 599 514) (set-frame-parameter nil 'left-fringe -6))
            (((5 8 8 15 15) 601 514) (set-frame-parameter nil 'left-fringe nil))
            (((5 8 9 15 15) 602 514) (set-frame-parameter nil 'right-fringe -9))
            (((5 8 9 20 15) 607 514) (set-frame-parameter nil 'scroll-bar-width 20))
            (((5 8 9 15 15) 602 514) (set-frame-parameter nil 'scroll-bar-width 0))
            (((5 8 9 15 15) 602 514) (set-frame-parameter nil 'scroll-bar-width nil))
            (((5 8 9 15 15) 602 529) (set-frame-parameter nil 'horizontal-scroll-bars t))
            (((5 8 9 15 18) 602 532) (set-frame-parameter nil 'scroll-bar-height 18))
            (((5 8 9 15 15) 602 529) (set-frame-parameter nil 'scroll-bar-height 0))
            (((5 8 9 15 15) 602 529) (set-frame-parameter nil 'scroll-bar-height nil)))
          (+ (float-time) 16)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("decoration-parameters-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to measure tab-bar redisplay; run under a descendant-aware guard"]
fn macos_tab_bar_uses_the_redisplayed_height() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-tab-state ()
        (let ((root (frame-root-window)))
          (list (frame-parameter nil 'tab-bar-lines) (tab-bar-height) (tab-bar-height nil t)
                (frame-native-height) (frame-text-height) (frame-height)
                (window-pixel-top root) (window-pixel-height root))))
      (defun qa-tab-check-posn (height)
        (let* ((frame (selected-frame))
               (left (frame-parameter frame 'internal-border-width))
               (right (- (frame-pixel-width frame) left)))
          (when (> height 0)
            (dolist (probe (list (list left 0 'tab-bar)
                                 (list (1- right) (1- height) 'tab-bar)
                                 (list (1- left) 0 nil)
                                 (list right 0 nil)
                                 (list left height nil)))
              (let* ((x (nth 0 probe)) (y (nth 1 probe))
                     (position (posn-at-x-y x y frame)))
                (unless (and (eq (posn-window position) frame)
                             (eq (posn-area position) (nth 2 probe))
                             (equal (posn-x-y position) (cons x y)))
                  (prin1 (list 'unexpected-tab-position probe position)
                         #'external-debugging-output)
                  (kill-emacs 45)))))))
      (defun qa-tab-verify (steps deadline)
        (let ((expected (caar steps)) (actual (qa-tab-state)))
          (cond
           ((equal expected actual)
            (qa-tab-check-posn (nth 6 actual))
            (if (cdr steps)
                (progn (eval (cadr (cadr steps)) t)
                       (run-at-time 0.1 nil #'qa-tab-verify (cdr steps) (+ (float-time) 10)))
              (prin1 'tab-bar-height-ok #'external-debugging-output)
              (kill-emacs 42)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-tab-verify steps deadline))
           (t (prin1 (list 'unexpected-tab-bar expected actual) #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.1 nil #'qa-tab-verify
          '(((0 0 0 508 504 36 0 490))
            ((1 2 16 508 488 34 16 474)
             (progn
               (set-frame-parameter nil 'tab-bar-lines 1)
               (unless (equal (qa-tab-state) '(1 2 16 508 490 35 14 476))
                 (kill-emacs 44))))
            ((2 2 16 508 488 34 16 474) (set-frame-parameter nil 'tab-bar-lines 2))
            ((1 1 14 508 490 35 14 476) (set-face-attribute 'tab-bar-tab nil :box nil))
            ((2 3 32 508 472 33 32 458)
             (progn (setq auto-resize-tab-bars 'grow-only)
                    (set-face-attribute 'tab-bar-tab nil :box '(:line-width (1 . 9)))))
            ((2 1 14 508 472 33 32 458) (set-face-attribute 'tab-bar-tab nil :box nil))
            ((1 1 14 508 490 35 14 476)
             (progn (setq auto-resize-tab-bars t) (force-mode-line-update t)))
            ((1 1 14 508 490 35 14 476) (setq tab-bar-format nil))
            ((0 0 0 508 504 36 0 490) (force-mode-line-update t)))
          (+ (float-time) 16)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("tab-bar-height-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to measure wrapped tabs; run under a descendant-aware guard"]
fn macos_tab_bar_wraps_across_the_inner_frame_width() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-tab-caption ()
        (make-string 60 ?a))
      (defun qa-tab-wrap-verify (deadline)
        (let* ((column (frame-char-width))
               (line (frame-char-height))
               (cols (/ (frame-inner-width) column))
               (rows (/ (+ 60 cols -1) cols))
               (bar (* rows line))
               (root (frame-root-window))
               (actual (list (frame-parameter nil 'tab-bar-lines)
                             (tab-bar-height nil t) (window-pixel-top root)
                             (window-pixel-height (minibuffer-window))))
               (expected (list rows bar bar line)))
          (cond
           ((and (>= rows 2) (= (frame-text-cols) 25) (equal actual expected))
            (prin1 'tab-bar-wrap-ok #'external-debugging-output)
            (kill-emacs 42))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-tab-wrap-verify deadline))
           (t (prin1 (list 'unexpected-tab-wrap expected actual) #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (setq auto-resize-tab-bars t tab-bar-auto-width nil tab-bar-truncate nil)
          (setq tab-bar-format '(qa-tab-caption))
          (tab-bar-mode 1)
          (set-face-attribute 'tab-bar nil :family (face-attribute 'default :family) :box nil)
          (set-frame-width nil 25)
          (force-mode-line-update t)
          (run-at-time 0.5 nil
            (lambda ()
              (message nil)
              (qa-tab-wrap-verify (+ (float-time) 10)))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("tab-bar-wrap-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to measure automatic tab width; run under a descendant-aware guard"]
fn macos_tab_bar_redisplays_automatic_width() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-auto-tab-verify (expected deadline)
        (let ((rows (frame-parameter nil 'tab-bar-lines))
              (height (tab-bar-height nil t))
              (root (frame-root-window)))
          (cond
           ((and (= (frame-text-cols) 25) (= rows expected)
                 (= (window-pixel-top root) height))
            (if (= expected 1)
                (progn
                  (setq tab-bar-auto-width nil)
                  (force-mode-line-update t)
                  (run-at-time 0.1 nil #'qa-auto-tab-verify 2 (+ (float-time) 10)))
              (prin1 'automatic-tab-width-ok #'external-debugging-output)
              (kill-emacs 42)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-auto-tab-verify expected deadline))
           (t (prin1 (list 'unexpected-auto-tab-width expected rows height)
                     #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.4 nil
            (lambda ()
              (setq auto-resize-tab-bars t tab-bar-auto-width t tab-bar-truncate nil)
              (tab-bar-mode 1)
              (let ((inhibit-message t))
                (tab-bar-rename-tab "Long tab 0")
                (dotimes (n 2)
                  (tab-bar-new-tab)
                  (tab-bar-rename-tab (format "Long tab %d" (1+ n)))))
              (set-frame-width nil 25)
              (message nil)
              (force-mode-line-update t)
              (run-at-time 0.1 nil #'qa-auto-tab-verify 1 (+ (float-time) 10)))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("automatic-tab-width-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to measure buffer text; run under a descendant-aware guard"]
fn macos_buffer_text_pixel_size_measures_undisplayed_text() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'subr-x)
      (defun qa-buffer-measure ()
        (let ((shown (window-buffer))
              (column (frame-char-width))
              (line (frame-char-height)))
          (with-temp-buffer
            (let* ((buffer (current-buffer))
                   (text (concat "ab" (propertize "XX" 'display '(space :width (17))) "c"))
                   (width (+ (* column 3) 17))
                   (expected (cons width line)))
              (insert text)
              (let ((measured (buffer-text-pixel-size nil nil t)))
                (unless (and (equal measured expected)
                             (= (string-pixel-width text) width)
                             (eq (current-buffer) buffer)
                             (eq (window-buffer) shown))
                  (prin1 (list 'unexpected-buffer-measure measured expected)
                         #'external-debugging-output)
                  (kill-emacs 43)))
              (erase-buffer)
              (insert "abc\ndefghi")
              (unless (and (equal (buffer-text-pixel-size nil nil t line)
                                  (cons (* 6 column) line))
                           (equal (buffer-text-pixel-size nil nil nil line)
                                  (cons (* 3 column) line))
                           (equal (buffer-text-pixel-size nil nil 0)
                                  (cons 0 (* 10 line))))
                (prin1 'unexpected-buffer-size-limit #'external-debugging-output)
                (kill-emacs 44))
              (erase-buffer)
              (let* ((font '(:family "Helvetica"))
                     (reference (string-pixel-width (propertize "W" 'face font)))
                     (space (propertize "WW" 'face font 'display
                              '(space :relative-width 2.5 :width invalid-width
                                      :height (30) :ascent (2))))
                     (width (+ (* 3 column) (truncate (* 2.5 reference)))))
                (insert "ab" space "c")
                (let ((measured (buffer-text-pixel-size nil nil t)))
                  (unless (and (= (car measured) width)
                               (> (cdr measured) 30)
                               (= (string-pixel-width (buffer-string)) width))
                    (prin1 (list 'unexpected-stretch-size measured width)
                           #'external-debugging-output)
                    (kill-emacs 45))))))
          (prin1 'buffer-pixel-size-ok #'external-debugging-output)
          (kill-emacs 42)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.2 nil #'qa-buffer-measure))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("buffer-pixel-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to measure a selected text range; run under a descendant-aware guard"]
fn macos_window_text_pixel_size_preserves_display_offsets() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-window-measure ()
        (let ((window (selected-window))
              (column (frame-char-width))
              (line (frame-char-height)))
          (with-temp-buffer
            (set-window-buffer window (current-buffer))
            (setq-local tab-width 8)
            (insert "ab\tc")
            (let ((whole (cons (* 9 column) line))
                  (slice (cons (* 7 column) line)))
              (unless (and (equal (window-text-pixel-size window nil nil t) whole)
                           (equal (window-text-pixel-size window '(1 . 0) nil t) whole)
                           (equal (window-text-pixel-size window 2 4 t) slice)
                           (equal (window-text-pixel-size window nil nil t nil nil t)
                                  (cons (* 9 column) 0)))
                (kill-emacs 43)))
            (erase-buffer)
            (insert (propertize "abc" 'face '(:box (:line-width 1))))
            (unless (and (equal (window-text-pixel-size window nil nil t)
                                (cons (+ (* 3 column) 2) (+ line 2)))
                         (equal (window-text-pixel-size window 2 3 t)
                                (cons column (+ line 2))))
              (kill-emacs 44))
            (erase-buffer)
            (setq-local line-prefix "< ")
            (let ((empty (window-text-pixel-size window 1 1))
                  (ignore-empty (window-text-pixel-size window 1 1 nil nil nil t)))
              (insert "abc\ndef")
              (let ((measurements (list empty ignore-empty
                                        (window-text-pixel-size window 1 5)
                                        (window-text-pixel-size window 4 4)
                                        (window-text-pixel-size window 5 5))))
                (unless (equal measurements
                               (list (cons (* 2 column) line)
                                     (cons (* 2 column) 0)
                                     (cons (* 5 column) (* 2 line))
                                     (cons (* -5 column) line)
                                     (cons (* 2 column) line)))
                  (prin1 measurements #'external-debugging-output)
                  (kill-emacs 45)))))
          (prin1 'window-pixel-size-ok #'external-debugging-output)
          (kill-emacs 42)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.2 nil #'qa-window-measure))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("window-pixel-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_window_text_pixel_size_measures_continuation_prefixes() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-continuation-prefix-check (window)
        (with-current-buffer (window-buffer window)
          (let ((measurements (list (window-text-pixel-size window 1 12)
                                    (window-text-pixel-size window 1 12 nil nil nil t)
                                    (window-text-pixel-size window 12 12)
                                    (window-text-pixel-size window 1 7 42)
                                    (window-text-pixel-size window 12 25 t))))
            (unless (equal measurements '((81 . 28) (81 . 14) (14 . 14) (42 . 28) (77 . 28)))
              (prin1 measurements #'external-debugging-output)
              (kill-emacs 43)))
          (erase-buffer)
          (setq-local wrap-prefix nil)
          (insert "abcdefghijklmnopq\nend")
          (put-text-property 1 2 'line-prefix ">>>>")
          (put-text-property 4 9 'wrap-prefix "!")
          (put-text-property 9 15 'wrap-prefix "^^^")
          (let ((measurements (list (window-text-pixel-size window 8 8)
                                    (window-text-pixel-size window 8 11)
                                    (window-text-pixel-size window 1 12 42))))
            (unless (equal measurements '((7 . 14) (28 . 14) (42 . 56)))
              (prin1 measurements #'external-debugging-output)
              (kill-emacs 44))))
        (prin1 'continuation-prefix-size-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-continuation-prefix-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-continuation-prefix*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-partial-width-windows nil wrap-prefix ">>")
            (insert "abcdefghij0123456789\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-continuation-prefix-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-continuation-prefix-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("continuation-prefix-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_window_text_pixel_size_preserves_tabs_across_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-tab-size-check (window)
        (let ((measurements
               (list (window-text-pixel-size window 1 10)
                     (window-text-pixel-size window 1 17)
                     (window-text-pixel-size window 10 10)
                     (window-text-pixel-size window 10 10 81)
                     (window-text-pixel-size window 10 12 42)
                     (window-text-pixel-size window 11 14)
                     (window-text-pixel-size window 12 12 42)
                     (window-text-pixel-size window 29 29))))
          (unless (equal measurements
                         '((81 . 28) (81 . 56) (0 . 14) (14 . 14)
                           (21 . 14) (35 . 14) (0 . 14) (-21 . 14)))
            (prin1 measurements #'external-debugging-output)
            (kill-emacs 43)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local tab-width 17 line-prefix "< ")
          (insert "ABCDEFGHIJKLMNOP\tQRSTUV\tWXYZ\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-wide-tab-size-check window))
      (defun qa-wide-tab-size-check (window)
        (with-current-buffer (window-buffer window)
          (let ((measurements
                 (list (window-text-pixel-size window 18 19)
                       (window-text-pixel-size window 18 19 42)
                       (window-text-pixel-size window 18 (point-max))
                       (window-text-pixel-size window 30 31)
                       (window-text-pixel-size window 30 (point-max)))))
            (unless (equal measurements '((0 . 14) (14 . 14) (35 . 14) (0 . 14) (14 . 14)))
              (prin1 measurements #'external-debugging-output)
              (kill-emacs 44)))
          (erase-buffer)
          (setq-local line-prefix nil wrap-prefix nil)
          (insert "ABCDEFGHIJKLMNOP\tQRSTUV\tWXYZ\nabcdefghij\nmore-more\nlast")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-tab-at-fringe-check window))
      (defun qa-tab-at-fringe-check (window)
        (let ((measurement (window-text-pixel-size window 23 24 42)))
          (unless (equal measurement '(42 . 28))
            (prin1 measurement #'external-debugging-output)
            (kill-emacs 45)))
        (prin1 'tab-size-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-tab-size-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-tab-size*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right
                        word-wrap nil tab-width 8 wrap-prefix ">>")
            (insert "ABCDEFGHI\tklmno\tPQRSTUV WXYZ\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-tab-size-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-tab-size-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("tab-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_tab_redisplay_preserves_positions_on_both_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-tab-redisplay-check (window)
        (let* ((rows (window-lines-pixel-dimensions window 0 3 t))
               (points (mapcar (lambda (position)
                                 (let ((posn (posn-at-point position window)))
                                   (list (posn-point posn) (posn-x-y posn)
                                         (posn-object-width-height posn))))
                               '(10 11 16 17)))
               (hits (mapcar (lambda (xy)
                               (let ((posn (posn-at-x-y (car xy) (cdr xy) window)))
                                 (list (posn-point posn) (posn-object-x-y posn)
                                       (posn-object-width-height posn))))
                             '((69 . 0) (31 . 14) (79 . 28) (0 . 84)))))
          (unless (equal (list rows points hits)
                         '(((81 . 14) (81 . 28) (76 . 42) (77 . 56))
                           ((10 (14 . 14) (31 . 14)) (11 (45 . 14) (7 . 14))
                            (16 (14 . 28) (62 . 14)) (17 (14 . 42) (7 . 14)))
                           ((10 (6 . 0) (18 . 14)) (10 (17 . 0) (31 . 14))
                            (17 (3 . 0) (0 . 14)) (33 (-21 . 14) (7 . 14)))))
            (prin1 (list rows points hits) #'external-debugging-output)
            (kill-emacs 43)))
        (prin1 'tab-redisplay-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-tab-redisplay-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-tab-redisplay*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right
                        word-wrap nil tab-width 8 wrap-prefix ">>")
            (insert "ABCDEFGHI\tklmno\tPQRSTUV WXYZ\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-tab-redisplay-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-tab-redisplay-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("tab-redisplay-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_tab_redisplay_preserves_prefixes_and_word_boundaries() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-leading-tab-check (window)
        (let* ((posn (posn-at-point 1 window))
               (observed (list (window-lines-pixel-dimensions window 0 2 t)
                               (posn-x-y posn) (posn-object-width-height posn)
                               (window-text-pixel-size window 27 27)
                               (window-text-pixel-size window 27 27 42)
                               (window-text-pixel-size window 28 28)
                               (window-text-pixel-size window 28 28 42))))
          (unless (equal observed '(((119 . 14) (77 . 28) (77 . 42)) (14 . 0) (105 . 14)
                                   (0 . 14) (14 . 14) (0 . 14) (14 . 14)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 43)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local word-wrap t tab-width 8)
          (insert "first one\tsecond set\tthird segment\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-word-tab-check window))
      (defun qa-word-tab-check (window)
        (let* ((posn (posn-at-point 7 window))
               (observed (list (window-lines-pixel-dimensions window 0 3 t)
                               (posn-x-y posn) (posn-object-width-height posn))))
          (unless (equal observed '(((56 . 14) (70 . 28) (63 . 42) (49 . 56)) (14 . 14) (7 . 14)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 44)))
        (prin1 'tab-word-boundaries-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-tab-word-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-tab-word*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right
                        word-wrap nil tab-width 17 line-prefix "< " wrap-prefix ">>")
            (insert "\talpha bravo charlie\tomega\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-leading-tab-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-tab-word-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("tab-word-boundaries-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_tab_redisplay_follows_bidi_glyph_order() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-mixed-tab-check (window)
        (let* ((tab (posn-at-point 9 window))
               (hit (posn-at-x-y 60 0 window))
               (observed (list (posn-x-y tab) (posn-object-width-height tab)
                               (posn-point hit) (posn-object-width-height hit))))
          (unless (equal observed '((14 . 15) (31 . 14) 9 (26 . 14)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 43)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local bidi-paragraph-direction 'right-to-left)
          (insert "שלום abc\tעולם def\tסוף ghi\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-rtl-tab-check window))
      (defun qa-rtl-tab-check (window)
        (let ((observed (mapcar (lambda (position)
                                   (posn-x-y (posn-at-point position window)))
                                 '(9 10 15 19))))
          (unless (equal observed '((66 . 15) (35 . 15) (52 . 30) (66 . 44)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 44)))
        (with-current-buffer (window-buffer window)
          (setq-local word-wrap t))
        (redisplay t)
        (run-at-time 0.5 nil #'qa-rtl-tab-size-check window))
      (defun qa-rtl-tab-size-check (window)
        (let ((observed (list (window-text-pixel-size window 1 9 55)
                              (window-text-pixel-size window 1 18 42)
                              (window-text-pixel-size window 19 19 42))))
          (unless (equal observed '((55 . 29) (42 . 86) (0 . 0)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 46)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local bidi-paragraph-direction 'left-to-right word-wrap nil)
          (insert "abc العربية\tdef العربية\tghi العربية\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-shaped-tab-check window))
      (defun qa-shaped-tab-check (window)
        (let ((observed (mapcar (lambda (position)
                                  (let ((posn (posn-at-point position window)))
                                    (list (posn-x-y posn) (posn-object-width-height posn))))
                                '(5 12))))
          (unless (equal observed '(((53 . 0) (4 . 17)) ((14 . 17) (31 . 14))))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 45)))
        (prin1 'bidi-tab-redisplay-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-bidi-tab-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-bidi-tab*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right bidi-display-reordering t
                        auto-composition-mode t
                        word-wrap nil tab-width 8 wrap-prefix ">>")
            (insert "abc שלום\tdef עולם\tghi סוף\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-mixed-tab-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-bidi-tab-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("bidi-tab-redisplay-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_styled_tabs_use_font_metrics_and_prefix_hit_widths() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-small-tab-check (window)
        (let* ((posn (posn-at-point 10 window))
               (observed (list (posn-x-y posn) (posn-object-width-height posn))))
          (unless (equal observed '((63 . 4) (17 . 9)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 43)))
        (with-current-buffer (window-buffer window)
          (put-text-property 10 11 'face '(:height 2.0)))
        (redisplay t)
        (run-at-time 0.5 nil #'qa-large-tab-check window))
      (defun qa-large-tab-check (window)
        (let* ((posn (posn-at-point 10 window))
               (hit (posn-at-x-y 80 0 window))
               (observed (list (window-lines-pixel-dimensions window 0 0 t)
                               (posn-x-y posn) (posn-object-width-height posn)
                               (posn-point hit) (posn-object-width-height hit))))
          (unless (equal observed '(((81 . 28)) (14 . 14) (31 . 28) 10 (18 . 28)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 44)))
        (with-current-buffer (window-buffer window)
          (remove-text-properties 10 11 '(face nil))
          (setq-local tab-width 4 line-prefix "< " wrap-prefix "\t>"))
        (redisplay t)
        (run-at-time 0.5 nil #'qa-prefix-tab-check window))
      (defun qa-prefix-tab-check (window)
        (let* ((hit (posn-at-x-y 14 14 window))
               (observed (list (posn-point hit) (posn-object-x-y hit)
                               (posn-object-width-height hit))))
          (unless (equal observed '(10 (14 . 0) (28 . 14)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 45)))
        (prin1 'styled-tab-redisplay-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-styled-tab-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-styled-tab*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right
                        word-wrap nil tab-width 8 wrap-prefix ">>")
            (insert "ABCDEFGHI\tklmno\tPQRSTUV WXYZ\nend")
            (put-text-property 10 11 'face '(:height 0.7))
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-small-tab-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-styled-tab-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("styled-tab-redisplay-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_window_text_pixel_size_measures_word_wrap() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-word-size-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (unless (null (default-value 'word-wrap-by-category))
                (error "Unexpected category wrapping default"))
              (let ((plain (list (window-text-pixel-size window 1 7 42)
                                 (window-text-pixel-size window 5 5 42)
                                 (window-text-pixel-size window 1 9))))
                (unless (equal plain '((42 . 14) (0 . 14) (81 . 14)))
                  (error "Unexpected word wrapping %S" plain)))
              (setq-local line-prefix "< " wrap-prefix ">>")
              (let ((prefixed (list (window-text-pixel-size window 5 5 42)
                                    (window-text-pixel-size window 9 9 42)
                                    (window-text-pixel-size window 1 17))))
                (unless (equal prefixed '((42 . 28) (14 . 14) (81 . 42)))
                  (error "Unexpected prefix in word wrapping %S" prefixed)))
              (erase-buffer)
              (insert "漢字とひらがな、カタカナ 絵文字👩‍💻 テキスト\n末尾")
              (let ((ordinary (window-text-pixel-size window 1 14)))
                (setq-local word-wrap-by-category t)
                (let ((category (window-text-pixel-size window 1 14)))
                  (unless (equal (list ordinary category) '((81 . 61) (81 . 47)))
                    (error "Unexpected category wrapping %S %S" ordinary category))))
              (prin1 'word-wrap-size-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-word-size-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-word-size*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right word-wrap t)
            (insert "ABC DEF GHI JKL MNO tail\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-word-size-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-word-size-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("word-wrap-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_word_wrap_redisplay_preserves_word_and_prefix_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-word-rows-check (window)
        (condition-case failure
            (let ((rows (window-lines-pixel-dimensions window 0 3 t))
                  (newline (posn-at-point 25 window)))
              (unless (and (equal rows '((56 . 14) (56 . 28) (63 . 42) (28 . 56)))
                           (equal (pos-visible-in-window-p 9 window t) '(0 14))
                           (equal (posn-object-width-height newline) '(7 . 14)))
                (error "Unexpected word wrapping geometry %S %S" rows newline))
              (with-current-buffer (window-buffer window)
                (setq-local line-prefix "< " wrap-prefix ">>")
                (put-text-property 5 8 'face '(:height 1.5 :box t))
                (goto-char 1))
              (set-window-start window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-word-box-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-word-box-check (window)
        (condition-case failure
            (let ((boxed (posn-at-point 5 window))
                  (space (pos-visible-in-window-p 8 window t)))
              (unless (and (equal (posn-object-width-height boxed) '(12 . 23))
                           (equal space '(49 21)))
                (error "Unexpected boxed word geometry %S %S" boxed space))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (setq-local word-wrap nil line-prefix nil wrap-prefix nil)
                (insert "abcdefghijklmnopq\nend")
                (put-text-property 1 2 'line-prefix ">>>>")
                (put-text-property 4 9 'wrap-prefix "!")
                (put-text-property 9 15 'wrap-prefix "^^^")
                (goto-char 1))
              (set-window-start window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-dynamic-prefix-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 44))))
      (defun qa-dynamic-prefix-check (window)
        (condition-case failure
            (let ((start (pos-visible-in-window-p 8 window t))
                  (rows (window-lines-pixel-dimensions window 0 2 t)))
              (unless (and (equal start '(7 14))
                           (equal rows '((77 . 14) (84 . 28) (28 . 42))))
                (error "Unexpected continuation prefix geometry %S %S" start rows))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (insert "abcdefghijklmnopqrstuvwxyzABCDEQRST\nend")
                (let ((overlay (make-overlay 12 20)))
                  (overlay-put overlay 'window window)
                  (overlay-put overlay 'wrap-prefix "~~~"))
                (goto-char 1))
              (set-window-start window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-overlay-prefix-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 45))))
      (defun qa-overlay-prefix-check (window)
        (condition-case failure
            (let ((start (pos-visible-in-window-p 12 window t))
                  (hit (posn-at-point 12 window)))
              (unless (and (equal start '(21 14))
                           (= (posn-point hit) 12)
                           (equal (posn-x-y hit) '(21 . 14)))
                (error "Unexpected overlay prefix geometry %S %S" start hit))
              (prin1 'native-word-rows-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 46))))
      (defun qa-word-rows-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-word-rows*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right word-wrap t)
            (insert "ABC DEF GHI JKL MNO tail\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-word-rows-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-word-rows-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-word-rows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_display_strings_use_native_window_geometry() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-render-case-buffer nil)
      (defvar qa-render-cases
        '((display "Q漢" "XYZ tail\nend" nil 1 4 (61 . 16) (54 . 30)
           ((2 19 0) (5 26 2) (10 0 16)) ((1 2 19 16)))
          (line-prefix ">>" "XYZ tail\nend" (:height 2.0) 1 4 (91 . 28) (84 . 56)
           ((1 28 11) (10 28 39)) ((1 2 35 28)))
          (before-string "B1\nB2" "XYZ tail\nend" nil 1 4 (21 . 14) (56 . 28)
           ((1 14 14) (10 0 28)) ((1 2 7 14)))
          (display 21 "X tail\nend" nil 1 2 (147 . 14) (151 . 42)
           ((2 147 0)) ((1 2 151 14) (2 4 14 14)))
          (display 48 "XYZ tail\nend" nil 1 4 (147 . 14) (21 . 14)
           ((2 336 0) (3 336 0) (4 42 28)) ((1 2 0 0) (2 4 0 14)))
          (display 48 "X" nil 1 2 (147 . 14) (0 . 14)
           nil ((2 2 0 14)))))
      (defun qa-render-string-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((whole (window-text-pixel-size window))
                    (first (car (window-lines-pixel-dimensions window 0 0 t))))
                (unless (and (equal whole (nth 7 case)) (equal first (nth 6 case)))
                  (error "Incorrect display string dimensions %S %S %S" case whole first)))
              (dolist (caret (nth 8 case))
                (let ((actual (pos-visible-in-window-p (car caret) window t)))
                  (unless (equal actual (cdr caret))
                    (error "Incorrect display string caret %S %S %S" case caret actual))))
              (dolist (range (nth 9 case))
                (let ((actual (window-text-pixel-size window (car range) (nth 1 range))))
                  (unless (equal actual (cons (nth 2 range) (nth 3 range)))
                    (error "Incorrect display string measurement %S %S %S" case range actual))))
              (qa-render-string-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-render-string-next (window)
        (if qa-render-cases
            (let* ((case (pop qa-render-cases))
                   (buffer (generate-new-buffer " *native-display-string-geometry*")))
              (with-current-buffer buffer
                (setq-local bidi-paragraph-direction 'left-to-right
                            truncate-partial-width-windows nil mode-line-format nil
                            tab-line-format nil header-line-format nil)
                (insert (nth 2 case))
                (let* ((kind (car case)) (value (nth 1 case)) (face (nth 3 case))
                       (text (if (integerp value) (make-string value ?y) (copy-sequence value)))
                       (from (nth 4 case)) (to (nth 5 case)))
                  (when face (put-text-property 0 (length text) 'face face text))
                  (cond ((eq kind 'display) (put-text-property from to 'display text))
                        ((eq kind 'line-prefix) (setq-local line-prefix text))
                        (t (overlay-put (make-overlay from to) kind text))))
                (goto-char 1))
              (set-window-buffer window buffer)
              (when qa-render-case-buffer (kill-buffer qa-render-case-buffer))
              (setq qa-render-case-buffer buffer)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-render-string-check window case))
          (prin1 'native-display-strings-geometry-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-render-string-setup ()
        (let ((window (split-window (selected-window) -26 'right)))
          (select-window window)
          (set-window-margins window 0 0)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (qa-render-string-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-render-string-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-display-strings-geometry-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit windows to compare native split sizes; run under a descendant-aware guard"]
fn macos_split_window_uses_native_pixel_sizes() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-split-window-pixels ()
        (let* ((old (selected-window))
               (height (window-pixel-height old))
               (line (frame-char-height))
               (top (window-pixel-top old))
               (rounded (* line (round (/ height 2) line))))
          (let* ((window-resize-pixelwise nil)
                 (new (split-window)))
            (unless (and (= (window-pixel-height new) rounded)
                         (= (window-pixel-height old) (- height rounded))
                         (= (window-pixel-top old) top)
                         (= (window-pixel-top new) (+ top (- height rounded))))
              (kill-emacs 43))
            (delete-window new))
          (let* ((window-resize-pixelwise t)
                 (requested (+ (* 9 line) 2))
                 (new (split-window old requested 'below t))
                 (body (window-body-pixel-edges old)))
            (unless (and (= (window-pixel-height old) requested)
                         (= (window-pixel-height new) (- height requested))
                         (= (window-pixel-top new) (+ top requested))
                         (= (window-size old nil t) requested)
                         (= (window-size old nil nil 'ceiling) (ceiling requested line))
                         (= (window-total-height old 'floor) (/ requested line))
                         (= (window-body-height old t) (- (nth 3 body) (nth 1 body))))
              (kill-emacs 44))
            (delete-other-windows old))
          (unless (and (= (window-pixel-height old) height)
                       (= (window-pixel-top old) top))
            (kill-emacs 45))
          (prin1 'native-split-size-ok #'external-debugging-output)
          (kill-emacs 42)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.3 nil #'qa-split-window-pixels))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-split-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame and scrolls a tall image; run under a descendant-aware guard"]
fn macos_pixel_scroll_keeps_the_native_window_height() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'pixel-scroll)
      (defvar qa-original-height nil)
      (defun qa-tall-scroll-call (function)
        (condition-case err
            (funcall function)
          (error (prin1 err #'external-debugging-output) (kill-emacs 44))))
      (defun qa-tall-scroll-finish ()
        (let ((actual (list (window-start) (window-vscroll nil t)
                            (posn-point (posn-at-x-y 0 0))
                            (posn-point (posn-at-x-y 0 20))
                            (posn-point (posn-at-x-y 0 100))
                            (window-total-height)))
              (expected (list 1 1190 1 3 15 qa-original-height)))
          (unless (equal actual expected)
            (prin1 (list 'unexpected-tall-scroll expected actual) #'external-debugging-output)
            (kill-emacs 43)))
        (prin1 'native-tall-scroll-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-tall-scroll-step ()
        (set-window-start nil 3 t)
        (goto-char 3)
        (set-window-point nil 3)
        (run-at-time 0.3 nil
          (lambda ()
            (qa-tall-scroll-call
             (lambda ()
               (pixel-scroll-precision-scroll-up-page 10)
               (run-at-time 0.3 nil #'qa-tall-scroll-call #'qa-tall-scroll-finish))))))
      (defun qa-insert-tall-image ()
        (setq qa-original-height (window-total-height))
        (switch-to-buffer (get-buffer-create "Tall Image Fixture"))
        (insert "X\nbelow image\n")
        (put-text-property 1 2 'display
          '(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='1200'><rect width='40' height='1200' fill='red'/></svg>"))
        (goto-char 1)
        (set-window-start nil 1 t)
        (message nil)
        (run-at-time 0.4 nil #'qa-tall-scroll-call #'qa-tall-scroll-step))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-tall-scroll-call #'qa-insert-tall-image)
          (run-at-time 20 nil (lambda () (kill-emacs 45))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-tall-scroll-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to query native fonts; run under a descendant-aware guard"]
fn macos_font_at_returns_the_opened_font() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-font-at-metrics (text)
        (let* ((font (font-at 0 nil text))
               (glyphs (font-get-glyphs font 0 1 text))
               (info (font-info font))
               (queried (query-font font)))
          (and (fontp font 'font-object)
               (vectorp glyphs) (vectorp (aref glyphs 0))
               (> (aref (aref glyphs 0) 4) 0)
               (vectorp info) (vectorp queried)
               (list (font-get font :size) (font-get font :weight)
                     (font-get font :slant) (aref info 2)))))
      (defun qa-font-at-check ()
        (condition-case err
            (let* ((plain (qa-font-at-metrics "L"))
                   (explicit (qa-font-at-metrics
                              (propertize "L" 'face '(:family "Menlo" :height 120))))
                   (bold (qa-font-at-metrics (propertize "L" 'face 'bold)))
                   (cjk (qa-font-at-metrics "日"))
                   (emoji (qa-font-at-metrics "🙂")))
              (unless (and plain (zerop (car plain))
                           (equal explicit '(12 regular normal 12))
                           bold (eq (nth 1 bold) 'bold)
                           cjk emoji)
                (prin1 (list 'unexpected-font-at plain explicit bold cjk emoji)
                       #'external-debugging-output)
                (kill-emacs 43))
              (prin1 'native-font-at-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 44))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-font-at-check)
          (run-at-time 20 nil (lambda () (kill-emacs 45))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-at-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to verify fontset rules; run under a descendant-aware guard"]
fn macos_fontset_rules_update_native_font_metrics() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'subr-x)
      (defun qa-fontset-metrics (character family)
        (when (find-font (font-spec :family family))
          (let* ((text (string character))
                 (font (font-at 0 nil text))
                 (glyph (aref (font-get-glyphs font 0 1 text) 0))
                 (width (aref glyph 4))
                 (window (selected-window))
                 (previous (window-buffer window))
                 (visible-width
                  (with-temp-buffer
                    (insert text)
                    (unwind-protect
                        (progn
                          (set-window-buffer window (current-buffer))
                          (car (window-text-pixel-size window nil nil t)))
                      (set-window-buffer window previous)))))
            (unless (and (eq (font-get font :family) (intern family))
                         (> width 0) (= width (string-pixel-width text) visible-width))
              (error "Unexpected fontset metrics for %s: %S"
                     family (list (font-get font :family) width visible-width))))))
      (defun qa-fontset-check ()
        (condition-case err
            (let ((first '("Apple SD Gothic Neo" . "iso10646-1"))
                  (second '("Hiragino Sans GB" . "iso10646-1"))
                  (last '("Songti SC" . "iso10646-1")))
              (set-fontset-font t ?日 first)
              (unless (equal (fontset-font t ?日) first)
                (error "Unexpected replaced fontset rule: %S" (fontset-font t ?日)))
              (qa-fontset-metrics ?日 (car first))
              (set-fontset-font t ?日 second nil 'prepend)
              (set-fontset-font t ?日 last nil 'append)
              (let ((all (fontset-font t ?日 t)))
                (unless (and (equal (nth 0 all) second) (equal (nth 1 all) first)
                             (equal (nth 2 all) last))
                  (error "Unexpected fontset candidate order: %S" all)))
              (qa-fontset-metrics ?日 (car second))
              (set-fontset-font nil '(?日 . ?旧) first)
              (unless (and (equal (fontset-font nil ?日) first)
                           (equal (fontset-font nil ?旧) first)
                           (equal (fontset-font t ?日) second))
                (error "Frame-local fontset range changed the global rules"))
              (qa-fontset-metrics ?日 (car first))
              (prin1 'native-fontset-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-fontset-check)
          (run-at-time 20 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-fontset-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to select a named fontset; run under a descendant-aware guard"]
fn macos_frame_font_selects_a_named_fontset() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-named-fontset-check ()
        (condition-case err
            (let ((name "-*-menlo-medium-r-normal-*-12-*-*-*-*-*-fontset-qanative")
                  (alias "fontset-qanative")
                  (first '("Apple SD Gothic Neo" . "iso10646-1"))
                  (second '("Hiragino Sans GB" . "iso10646-1"))
                  (initial (fontset-font nil ?日)))
              (create-fontset-from-fontset-spec name)
              (set-fontset-font alias ?日 first)
              (let ((lookups (list (query-fontset (upcase alias))
                                   (query-fontset "*fontset-q?native")
                                   (query-fontset "fontset-qanative\\'" t))))
                (unless (and (member name (fontset-list))
                             (equal lookups (list name name name))
                             (equal (fontset-font nil ?日) initial))
                  (error "Unexpected fontset registration or lookup: %S %S %S"
                         (fontset-list) lookups (fontset-font nil ?日))))
              (set-frame-parameter nil 'font name)
              (unless (and (equal (face-attribute 'default :fontset) name)
                           (equal (fontset-font nil ?日) first))
                (error "Selecting the named fontset did not apply its rules"))
              (when (find-font (font-spec :family (car first)))
                (unless (eq (font-get (font-at 0 nil "日") :family) (intern (car first)))
                  (error "Named fontset did not select the configured family")))
              (set-fontset-font nil ?日 second)
              (unless (and (equal (fontset-font alias ?日) second)
                           (equal (fontset-font nil ?日) second))
                (error "The selected frame did not update the named fontset"))
              (set-frame-font "Menlo-12")
              (unless (and (equal (fontset-font nil ?日) initial)
                           (equal (fontset-font alias ?日) second))
                (error "Changing fonts did not leave the named fontset"))
              (prin1 'native-named-fontset-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-named-fontset-check)
          (run-at-time 20 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-named-fontset-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to compare fontset coverage across language environments"]
fn macos_language_environment_updates_fontset_fallbacks() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'subr-x)
      (defun qa-language-font-metrics (character expected-family)
        (let* ((text (string character)) (font (font-at 0 nil text))
               (glyph (aref (font-get-glyphs font 0 1 text) 0))
               (width (aref glyph 4))
               (window (selected-window)) (previous (window-buffer window))
               (shown (with-temp-buffer
                        (insert text)
                        (unwind-protect
                            (progn (set-window-buffer window (current-buffer))
                                   (car (window-text-pixel-size window nil nil t)))
                          (set-window-buffer window previous)))))
          (unless (and (> width 0) (= width (string-pixel-width text) shown)
                       (or (not (find-font (font-spec :family expected-family)))
                           (eq (font-get font :family) (intern expected-family))))
            (error "Unexpected fallback for %c in %s: %S"
                   character current-language-environment
                   (list (font-get font :family) width shown)))))
      (defun qa-language-font-check ()
        (condition-case err
            (progn
              (setq current-iso639-language nil)
              (set-language-environment "UTF-8")
              (qa-language-font-metrics ?日 "Arial Unicode MS")
              (qa-language-font-metrics ?한 "Arial Unicode MS")
              (qa-language-font-metrics ?ع "Geeza Pro")
              (qa-language-font-metrics ?א "Lucida Grande")
              (qa-language-font-metrics ?ก "Thonburi")
              (set-language-environment "Japanese")
              (qa-language-font-metrics ?日 "Hiragino Sans")
              (qa-language-font-metrics ?한 "Apple SD Gothic Neo")
              (prin1 'native-language-fontset-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-language-font-check)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-language-fontset-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to change its live font parameter; run under a descendant-aware guard"]
fn macos_live_frame_font_parameter_applies_the_opened_font() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-live-font-state ()
        (let* ((text "L") (font (font-at 0 nil text)) (info (font-info font)))
          (list (frame-parameter nil 'font) (frame-parameter nil 'font-parameter)
                (face-attribute 'default :family) (face-attribute 'default :height)
                (font-get font :family) (aref info 2) (aref info 3)
                (frame-char-width) (frame-char-height))))
      (defun qa-check-live-font (request family expected)
        (let ((actual (qa-live-font-state)))
          (unless (and (equal (car actual) (aref (font-info (font-at 0 nil "L")) 0))
                       (equal (nth 1 actual) request)
                       (equal (cddr actual) (append (list family (* 10 (cadr expected))) expected)))
            (error "Unexpected frame font state: %S" actual))))
      (defun qa-live-font-parameter-check ()
        (condition-case err
            (progn
              (set-frame-parameter nil 'font "Menlo-18")
              (qa-check-live-font "Menlo-18" "Menlo" '(Menlo 18 21 11 21))
              (when (find-font (font-spec :family "Tahoma"))
                (modify-frame-parameters nil '((font . "Tahoma-16")))
                (qa-check-live-font "Tahoma-16" "Tahoma" '(Tahoma 16 19 8 19)))
              (let ((previous (qa-live-font-state)))
                (dolist (invalid '(nil "Remacs Nonexistent QA Font 99382"))
                  (unless (condition-case nil
                              (progn (set-frame-parameter nil 'font invalid) nil)
                            (error t))
                    (error "Invalid font request did not signal an error"))
                  (unless (equal (qa-live-font-state) previous)
                    (error "Failed font request changed the live frame"))))
              (let ((opened (open-font (find-font (font-spec :family "Menlo")) 12)))
                (set-frame-parameter nil 'font opened)
                (unless (eq (frame-parameter nil 'font-parameter) opened)
                  (error "The original font object is no longer the font-parameter"))
                (qa-check-live-font opened "Menlo" '(Menlo 12 14 7 14)))
              (prin1 'native-live-frame-font-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-live-font-parameter-check)
          (run-at-time 20 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-live-frame-font-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to verify shared automatic fontsets; run under a descendant-aware guard"]
fn macos_frames_share_the_automatic_fontset_for_an_opened_font() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-automatic-fontset-check ()
        (condition-case err
            (let* ((first (selected-frame))
                   (startup (query-fontset "fontset-startup"))
                   (standard (query-fontset "fontset-standard"))
                   (spec '("Apple SD Gothic Neo" . "iso10646-1"))
                   (second (make-frame '((visibility . nil)))))
              (unwind-protect
                  (progn
                    (unless (and startup standard
                                 (member startup (fontset-list)) (member standard (fontset-list))
                                 (equal (face-attribute 'default :fontset first) startup)
                                 (equal (face-attribute 'default :fontset second) startup))
                      (error "Missing startup and standard fontsets: %S" (fontset-list)))
                    (set-fontset-font nil ?日 spec first)
                    (unless (equal (fontset-font startup ?日) spec)
                      (error "Updating a frame did not update its startup fontset"))
                    (set-frame-font "Menlo-16" nil (list first) t)
                    (let ((automatic (query-fontset "fontset-auto1")))
                      (unless (and automatic
                                   (equal (face-attribute 'default :fontset first) automatic)
                                   (equal (face-attribute 'default :fontset second) startup))
                        (error "Unexpected fontset after changing one frame: %S %S %S"
                               automatic (face-attribute 'default :fontset first)
                               (face-attribute 'default :fontset second)))
                      (set-frame-font "Menlo-16" nil (list second) t)
                      (unless (and (equal (face-attribute 'default :fontset second) automatic)
                                   (equal (fontset-font startup ?日) spec))
                        (error "Frames using the same font do not share an automatic fontset"))))
                (delete-frame second t))
              (prin1 'native-automatic-fontset-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-automatic-fontset-check)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-automatic-fontset-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to inspect fontset character tables; run under a descendant-aware guard"]
fn macos_fontset_info_describes_font_ranges_and_defaults() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'seq)
      (defun qa-fontset-info-opened-p (character)
        (seq-some (lambda (name) (string-match-p "Apple SD Gothic Neo-.*iso10646-1\\'" name))
                  (cdar (char-table-range (fontset-info nil) character))))
      (defun qa-fontset-info-finish (&optional deadline)
        (condition-case err
            (if (and deadline (not (qa-fontset-info-opened-p ?日)))
                (if (< (float-time) deadline)
                    (run-at-time 0.25 nil #'qa-fontset-info-finish deadline)
                  (error "The font opened by redisplay is missing from fontset-info"))
              (prin1 'native-fontset-info-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-fontset-info-check ()
        (condition-case err
            (let* ((snapshot (fontset-info nil))
                   (default (char-table-extra-slot snapshot 0))
                   (pattern "-*-*-*-*-*-*-*-*-*-*-*-*-gb2312.1980-0")
                   (generic "-*-*-*-*-*-*-*-*-*-*-*-*-iso10646-1")
                   (family "Apple SD Gothic Neo")
                   (custom "-*-Apple SD Gothic Neo-*-*-*-*-*-*-*-*-*-*-iso10646-1"))
              (unless (and (eq (char-table-subtype snapshot) 'fontset-info)
                           (char-table-p default) (null (char-table-subtype default))
                           (equal (caar (char-table-range default ?日)) pattern)
                           (equal (caar (char-table-range snapshot ?日)) generic)
                           (null (char-table-extra-slot (fontset-info t) 0)))
                (error "Unexpected automatic fontset information"))
              (set-fontset-font nil '(?本 . ?札) (cons family "iso10646-1"))
              (let ((updated (fontset-info nil)))
                (unless (and (equal (caar (char-table-range updated ?本)) custom)
                             (equal (caar (char-table-range updated ?札)) custom)
                             (equal (caar (char-table-range snapshot ?本)) generic)
                             (equal (caar (char-table-range updated ?日)) generic))
                  (error "Fontset range update affected unexpected entries: %S %S"
                         (char-table-range updated ?本) (char-table-range updated ?日))))
              (if (find-font (font-spec :family family))
                  (progn
                    (font-at 0 nil "本")
                    (unless (qa-fontset-info-opened-p ?本)
                      (error "The font opened for the range is missing from fontset-info"))
                    (set-fontset-font nil ?日 (cons family "iso10646-1"))
                    (switch-to-buffer (get-buffer-create "Fontset Visible Fixture"))
                    (insert "日")
                    (goto-char 1)
                    (redisplay t)
                    (run-at-time 0.25 nil #'qa-fontset-info-finish (+ (float-time) 10)))
                (qa-fontset-info-finish)))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-fontset-info-check)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-fontset-info-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_startup_records_the_opened_font_and_preserves_its_request() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-startup-font-request nil)
      (defun qa-startup-font-state (frame request suffix)
        (let* ((name (frame-parameter frame 'font))
               (actual-request (frame-parameter frame 'font-parameter))
               (fontset (face-attribute 'default :fontset frame))
               (info (font-info name frame)))
          (unless (and (stringp name) (vectorp info) (equal name (aref info 0))
                       (equal name (cdr (assq 'font (frame-parameters frame))))
                       (equal actual-request request)
                       (stringp fontset) (string-suffix-p suffix fontset)
                       (member fontset (fontset-list)))
            (error "Unexpected opened font or fontset: %S" (list name actual-request fontset)))
          (list name fontset)))
      (defun qa-startup-font-run ()
        (condition-case err
            (let* ((primary (selected-frame))
                   (requested qa-startup-font-request)
                   (same (equal requested "Tahoma-16"))
                   (initial (qa-startup-font-state primary requested "fontset-startup"))
                   (explicit (make-frame '((font . "Tahoma-16") (visibility . nil))))
                   (inherited (make-frame '((visibility . nil)))))
              (unless (equal (car (last (fontset-list)))
                             "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default")
                (error "The default fontset has an unexpected XLFD name"))
              (qa-startup-font-state explicit "Tahoma-16"
                                     (if same "fontset-startup" "fontset-auto1"))
              (unless (equal (qa-startup-font-state inherited requested "fontset-startup") initial)
                (error "The inherited font differs from the primary frame"))
              (set-frame-font "Menlo-18" nil (list primary) t)
              (qa-startup-font-state primary nil (if same "fontset-auto1" "fontset-auto2"))
              (unless (equal (qa-startup-font-state inherited requested "fontset-startup") initial)
                (error "Changing a frame font changed another frame's automatic fontset"))
              (prin1 'native-startup-font-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-startup-font-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    for (font, requested) in [
        (&[][..], "nil"),
        (&["--font", "Menlo-16"], r#""Menlo-16""#),
        (&["--font", "Tahoma-16"], r#""Tahoma-16""#),
    ] {
        let request = format!("(setq qa-startup-font-request {requested})");
        let mut args = vec!["-Q", "--init-directory", fixture.0.to_str().unwrap()];
        args.extend_from_slice(font);
        args.extend(["--eval", &request, "--eval", expression]);
        let (_, stderr, status) = remacs_before_deadline(&args);
        assert_eq!(status, 42, "{font:?}: {stderr}");
        assert!(stderr.contains("native-startup-font-ok"), "{font:?}: {stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_default_face_changes_update_the_installed_font() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-default-face-font-state (frame)
        (let* ((font (frame-parameter frame 'font))
               (opened (font-at 0 (frame-selected-window frame) "M"))
               (info (font-info opened frame)))
          (unless (and (fontp opened 'font-object)
                       (equal font (aref info 0))
                       (= (frame-char-width frame) (aref info 11))
                       (= (frame-char-height frame) (aref info 3)))
            (error "Frame metrics do not match its opened font: %S" font))
          (list font (frame-parameter frame 'font-parameter)
                (face-attribute 'default :fontset frame)
                (mapcar (lambda (attr) (face-attribute 'default attr frame))
                        '(:family :height :weight :slant)))))
      (defun qa-default-face-font-check ()
        (condition-case err
            (let ((frame (selected-frame))
                  (steps '(((:height 180) ("Menlo" 180 regular normal))
                           ((:weight bold) ("Menlo" 180 bold normal))
                           ((:font "Tahoma-16") ("Tahoma" 160 bold normal))
                           ((:height 140) ("Tahoma" 140 bold normal))
                           ((:family "Menlo") ("Menlo" 140 bold normal))
                           ((:slant italic) ("Menlo" 140 bold italic))))
                  (count 0))
              (unless (equal (cadr (qa-default-face-font-state frame)) "Menlo-16")
                (error "Missing startup font request"))
              (dolist (step steps)
                (apply #'set-face-attribute 'default frame (car step))
                (let ((state (qa-default-face-font-state frame)))
                  (setq count (1+ count))
                  (unless (and (null (nth 1 state))
                               (string-suffix-p (format "fontset-auto%d" count) (nth 2 state))
                               (equal (nth 3 state) (cadr step)))
                    (error "Unexpected default face font: %S" state))))
              (let* ((before (qa-default-face-font-state frame))
                     (invalid
                      (condition-case failure
                          (progn
                            (set-face-attribute 'default frame :font "Invalid-Native-Font-18562")
                            nil)
                        (error failure))))
                (unless (and (equal (cadr invalid) "Font not available")
                             (fontp (nth 2 invalid) 'font-spec)
                             (equal before (qa-default-face-font-state frame)))
                  (error "An invalid face font changed the frame: %S" invalid)))
              (prin1 'native-default-face-font-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-default-face-font-check)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--font",
        "Menlo-16",
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-default-face-font-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_default_face_keeps_opened_font_objects() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-face-object-check (frame family size)
        (let ((object (face-attribute 'default :font frame)))
          (unless (and (fontp object 'font-object)
                       (eq (font-get object :family) family)
                       (= (font-get object :size) size)
                       (equal (aref (font-info object frame) 0)
                              (frame-parameter frame 'font)))
            (error "Unexpected default face font object: %S" object))
          object))
      (defun qa-face-object-run ()
        (condition-case err
            (let* ((frame (selected-frame))
                   (initial (qa-face-object-check frame 'Menlo 16)))
              (set-face-attribute 'default frame :height 180)
              (when (eq initial (qa-face-object-check frame 'Menlo 18))
                (error "Scaling did not replace the font object"))
              (set-face-attribute 'default frame :font "Tahoma-16")
              (qa-face-object-check frame 'Tahoma 16)
              (set-face-attribute 'default frame :weight 'bold)
              (set-face-attribute 'default frame :font (font-spec :family "Menlo" :size 14))
              (qa-face-object-check frame 'Menlo 14)
              (unless (eq (face-attribute 'default :weight frame) 'bold)
                (error "A font spec changed an unspecified weight"))
              (let ((opened (open-font (find-font (font-spec :family "Tahoma" :weight 'normal))
                                       16 frame)))
                (set-face-attribute 'default frame :font opened)
                (unless (eq opened (qa-face-object-check frame 'Tahoma 16))
                  (error "The face did not retain the supplied font object"))
                (dolist (invalid '(nil []))
                  (let ((error-data
                         (condition-case failure
                             (progn (set-face-attribute 'default frame :font invalid) nil)
                           (error failure))))
                    (unless (and (equal (cadr error-data) "Invalid font or font-spec")
                                 (eq opened (face-attribute 'default :font frame)))
                      (error "An invalid value changed the face font: %S" invalid)))))
              (prin1 'native-default-face-object-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-face-object-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--font",
        "Menlo-16",
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-default-face-object-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_new_frames_inherit_default_face_fonts() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-scope-font-parameter nil)
      (defun qa-scope-font-state (frame)
        (let ((font (face-attribute 'default :font frame)))
          (unless (and (fontp font 'font-object)
                       (equal (aref (font-info font frame) 0)
                              (frame-parameter frame 'font)))
            (error "A frame has no matching opened default font"))
          (list (font-get font :family) (font-get font :size)
                (frame-parameter frame 'font-parameter))))
      (defun qa-scope-font-run ()
        (condition-case err
            (let* ((primary (selected-frame))
                   (secondary (make-frame '((visibility . nil))))
                   (explicit qa-scope-font-parameter))
              (unless (and (equal (qa-scope-font-state primary) (qa-scope-font-state secondary))
                           (= (cadr (qa-scope-font-state primary)) (if explicit 16 0)))
                (error "The initial font has the wrong requested size"))
              (set-face-attribute 'default nil :font "Tahoma-16")
              (unless (and (equal (qa-scope-font-state primary) '(Tahoma 16 nil))
                           (equal (qa-scope-font-state secondary) '(Tahoma 16 nil)))
                (error "An existing frame did not receive the default face font"))
              (let* ((third (make-frame '((visibility . nil))))
                     (current-family (if explicit 'Menlo 'Tahoma))
                     (initial (list current-family 16 explicit)))
                (unless (equal (qa-scope-font-state third) initial)
                  (error "A new frame did not use its default face or explicit font"))
                (set-face-attribute 'default t :font (font-spec :family "Menlo" :size 17))
                (let ((fourth (make-frame '((visibility . nil)))))
                  (unless (and (equal (qa-scope-font-state primary) '(Tahoma 16 nil))
                               (equal (qa-scope-font-state third) initial)
                               (equal (qa-scope-font-state fourth)
                                      (if explicit '(Menlo 16 "Menlo-16") '(Menlo 17 nil))))
                    (error "Setting the future default affected an existing frame")))
                (set-face-attribute 'default third :font (font-spec :size 14))
                (unless (equal (qa-scope-font-state third) (list current-family 14 nil))
                  (error "A size-only font spec changed the family"))
                (set-face-attribute 'default third :font (font-spec :name "Tahoma-16"))
                (unless (equal (qa-scope-font-state third) '(Tahoma 16 nil))
                  (error "A named font spec did not open the requested font")))
              (prin1 'native-default-face-scope-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-scope-font-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    for (options, requested) in [
        (&[][..], "nil"),
        (&["--font", "Menlo-16"][..], r#""Menlo-16""#),
    ] {
        let request = format!("(setq qa-scope-font-parameter {requested})");
        let mut args = vec!["-Q", "--init-directory", fixture.0.to_str().unwrap()];
        args.extend_from_slice(options);
        args.extend(["--eval", &request, "--eval", expression]);
        let (_, stderr, status) = remacs_before_deadline(&args);
        assert_eq!(status, 42, "{options:?}: {stderr}");
        assert!(stderr.contains("native-default-face-scope-ok"), "{options:?}: {stderr}");
    }
    for frame in ["t", "nil"] {
        std::fs::write(
            fixture.0.join("early-init.el"),
            format!(";;; -*- lexical-binding: t; -*-\n(set-face-attribute 'default {frame} :font \"Tahoma-16\")\n"),
        )
        .unwrap();
        let (_, stderr, status) = remacs_before_deadline(&[
            "--no-site-file",
            "--init-directory",
            fixture.0.to_str().unwrap(),
            "--eval",
            expression,
        ]);
        assert_eq!(status, 42, "{frame}: {stderr}");
        assert!(stderr.contains("native-default-face-scope-ok"), "{frame}: {stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_new_frames_inherit_default_face_styles() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-scalar-early nil)
      (defun qa-scalar-font-state (frame)
        (let* ((font (face-attribute 'default :font frame))
               (name (frame-parameter frame 'font))
               (info (font-info name frame)))
          (unless (and (fontp font 'font-object)
                       (vectorp info) (equal (aref info 0) name)
                       (or (zerop (font-get font :size))
                           (= (aref info 2) (font-get font :size)))
                       (null (frame-parameter frame 'font-parameter)))
            (error "A face style does not match its frame font"))
          (list (font-get font :family) (font-get font :size)
                (face-attribute 'default :weight frame))))
      (defun qa-scalar-font-run ()
        (condition-case err
            (let* ((primary (selected-frame))
                   (secondary (make-frame '((visibility . nil))))
                   (initial (qa-scalar-font-state primary))
                   (family (car initial)))
              (unless (and (equal initial (qa-scalar-font-state secondary))
                           (equal (cdr initial) (if qa-scalar-early '(17 bold) '(0 regular))))
                (error "Unexpected style before setting frame defaults: %S" initial))
              (unless qa-scalar-early
                (set-face-attribute 'default nil :height 180 :weight 'bold)
                (let ((third (make-frame '((visibility . nil))))
                      (expected (list family 18 'bold)))
                  (unless (and (equal (qa-scalar-font-state primary) expected)
                               (equal (qa-scalar-font-state secondary) expected)
                               (equal (qa-scalar-font-state third) expected))
                    (error "The new frame did not inherit the shared style"))
                  (set-face-attribute 'default t :family "Tahoma" :height 140 :weight 'regular)
                  (let ((fourth (make-frame '((visibility . nil)))))
                    (unless (and (equal (qa-scalar-font-state primary) expected)
                                 (equal (qa-scalar-font-state third) expected)
                                 (equal (qa-scalar-font-state fourth) '(Tahoma 14 regular)))
                      (error "A future face style did not stay scoped to new frames")))))
              (prin1 'native-default-face-scalar-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-scalar-font-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-default-face-scalar-ok"), "{stderr}");
    std::fs::write(
        fixture.0.join("early-init.el"),
        ";;; -*- lexical-binding: t; -*-\n(setq qa-scalar-early t)\n(set-face-attribute 'default t :height 170 :weight 'bold)\n",
    )
    .unwrap();
    let (_, stderr, status) = remacs_before_deadline(&[
        "--no-site-file",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-default-face-scalar-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_future_face_fonts_compose_with_later_attributes() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-future-font-state ()
        (let ((font (face-attribute 'default :font t)))
          (list (cond ((fontp font 'font-object) 'object)
                      ((fontp font 'font-spec) 'spec))
                (font-get font :family) (font-get font :size)
                (mapcar (lambda (attr) (face-attribute 'default attr t))
                        '(:family :height :weight :slant)))))
      (defun qa-future-installed-state (frame)
        (let ((font (face-attribute 'default :font frame)))
          (list (frame-parameter frame 'font)
                (font-get font :family) (font-get font :size)
                (face-attribute 'default :weight frame))))
      (defun qa-future-face-run ()
        (condition-case err
            (let* ((primary (selected-frame))
                   (initial (qa-future-installed-state primary))
                   (steps '(((:font "Tahoma-16")
                             (object Tahoma 16 ("Tahoma" 160 regular normal)) (Tahoma 16 regular))
                            ((:height 180)
                             (spec Tahoma nil ("Tahoma" 180 regular normal)) (Tahoma 18 regular))
                            ((:weight bold)
                             (spec Tahoma nil ("Tahoma" 180 bold normal)) (Tahoma 18 bold))
                            ((:font "Menlo-14")
                             (object Menlo 14 ("Menlo" 140 bold normal)) (Menlo 14 bold))
                            ((:family "Tahoma")
                             (spec nil nil ("Tahoma" 140 bold normal)) (Tahoma 14 bold)))))
              (dolist (step steps)
                (apply #'set-face-attribute 'default t (car step))
                (let ((state (qa-future-font-state))
                      (new (make-frame '((visibility . nil)))))
                  (unless (and (equal state (cadr step))
                               (equal (cdr (qa-future-installed-state new)) (caddr step))
                               (equal (qa-future-installed-state primary) initial))
                    (error "Unexpected future face font: %S" state))))
              (prin1 'native-default-face-composition-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-future-face-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-default-face-composition-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_font_properties_survive_opening_without_sharing_slots() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-font-property-run ()
        (condition-case err
            (let* ((entity (find-font (font-spec :family "Menlo")))
                   (marker (list 'entity))
                   (replacement (list 'object))
                   (another (list 'extra)))
              (unless (and (fontp entity 'font-entity)
                           (eq (font-put entity :qa-marker marker) marker)
                           (eq (font-get entity :qa-marker) marker))
                (error "The entity did not retain its extra property"))
              (let ((opened (open-font entity 14)))
                (unless (and (fontp opened 'font-object)
                             (eq (font-get opened :qa-marker) marker)
                             (eq (font-put opened :qa-marker replacement) replacement)
                             (eq (font-get opened :qa-marker) replacement)
                             (eq (font-get entity :qa-marker) marker)
                             (eq (font-put opened :qa-another another) another)
                             (eq (font-get opened :qa-another) another)
                             (null (font-get entity :qa-another))
                             (eq (condition-case failure
                                     (progn (font-put opened :size 18) nil)
                                   (wrong-type-argument (cadr failure)))
                                 'font-spec)
                             (= (font-get opened :size) 14))
                  (error "Opening or updating the font changed its property slots")))
              (let* ((font (open-font entity 14))
                     (attributes (font-face-attributes font)))
                (unless (and (equal (plist-get attributes :family) "Menlo")
                             (= (plist-get attributes :height) 141))
                  (error "Unexpected face attributes from the opened font: %S" attributes)))
              (prin1 'native-font-properties-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-font-property-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-properties-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_open_font_reuses_live_objects_and_close_preserves_properties() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-font-lifecycle-run ()
        (condition-case err
            (let* ((entity (find-font (font-spec :family "Helvetica" :weight 'regular)))
                   (font (open-font entity 19))
                   (other-size (open-font entity 21))
                   (tiny (open-font entity 1)))
              (unless (and (eq font (open-font entity 19 (selected-frame)))
                           (eq font (open-font entity 19.0))
                           (not (eq font other-size))
                           (= (font-get tiny :size) 1)
                           (= (aref (query-font tiny) 2) 2))
                (error "Opening fonts did not reuse live objects or realize the requested size"))
              (unless (and (eq (condition-case failure
                                   (progn (close-font entity t) nil)
                                 (wrong-type-argument (cadr failure)))
                               'font-object)
                           (eq (condition-case failure
                                   (progn (close-font other-size t) nil)
                                 (wrong-type-argument (cadr failure)))
                               'frame-live-p)
                           (null (close-font other-size))
                           (fontp other-size 'font-object)
                           (eq (font-get other-size :type) 'mac-ct)
                           (= (font-get other-size :size) 21))
                (error "Closing the font changed its metadata or skipped argument checks"))
              (when (string-match-p "remacs" (emacs-version))
                (let ((reopened (open-font entity 21)))
                  (unless (and (not (eq reopened other-size))
                               (font-has-char-p reopened ?A)
                               (null (font-has-char-p other-size ?A))
                               (eq font (open-font entity 19)))
                    (error "Closing the font affected the cache for live fonts"))))
              (prin1 'native-font-lifecycle-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-font-lifecycle-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-lifecycle-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens two AppKit frames; run under a descendant-aware guard"]
fn macos_set_frame_font_inherits_size_on_each_target_frame() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-frame-font-hook-calls 0)
      (defun qa-frame-font-summary (frame)
        (append (mapcar (lambda (attr) (face-attribute 'default attr frame))
                        '(:family :height :weight :slant))
                (list (frame-char-width frame) (frame-char-height frame))))
      (defun qa-frame-font-targets-run ()
        (condition-case err
            (let* ((first (selected-frame))
                   (second (make-frame '((visibility . nil))))
                   (bold (font-spec :family "Menlo" :weight 'bold))
                   (entity (find-font bold)))
              (unwind-protect
                  (progn
                    (set-frame-font "Menlo-17" nil (list first) t)
                    (set-frame-font "Menlo-19" nil (list second) t)
                    (set-frame-font entity nil (list first second) t)
                    (unless (equal (list (qa-frame-font-summary first) (qa-frame-font-summary second))
                                   '(("Menlo" 170 bold normal 10 20)
                                     ("Menlo" 190 bold normal 11 22)))
                      (error "A frame lost its size or the requested style"))
                    (set-frame-font bold nil (list first) t)
                    (unless (equal (qa-frame-font-summary first) '("Menlo" 170 bold normal 10 20))
                      (error "A size-less spec changed the size"))
                    (set-frame-font (font-spec :size 15) nil (list first) t)
                    (unless (equal (list (qa-frame-font-summary first) (qa-frame-font-summary second))
                                   '(("Menlo" 150 regular normal 9 18)
                                     ("Menlo" 190 bold normal 11 22)))
                      (error "A family-less spec changed the family or another frame"))
                    (add-hook 'after-setting-font-hook
                              (lambda () (setq qa-frame-font-hook-calls (1+ qa-frame-font-hook-calls))))
                    (select-frame first)
                    (set-frame-font "Menlo-18" nil (list second))
                    (let ((expected '((t (:family "Menlo" :foundry "nil" :slant normal
                                          :weight regular :height 150 :width normal)))))
                      (unless (and (equal (get 'default 'customized-face) expected)
                                   (equal (cadr (assq 'user (get 'default 'theme-face))) expected)
                                   (eq (face-attribute 'default :height t) 'unspecified)
                                   (= qa-frame-font-hook-calls 1))
                        (error "The font customization or hook differed from the selected frame")))
                    (let ((future (make-frame '((visibility . nil)))))
                      (unwind-protect
                          (unless (equal (list (qa-frame-font-summary first)
                                               (qa-frame-font-summary second)
                                               (qa-frame-font-summary future))
                                         '(("Menlo" 150 regular normal 9 18)
                                           ("Menlo" 180 regular normal 11 21)
                                           ("Menlo" 150 regular normal 9 18)))
                            (error "The new frame did not inherit the selected frame's font"))
                        (delete-frame future t))))
                (delete-frame second t))
              (prin1 'native-frame-font-targets-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-frame-font-targets-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-frame-font-targets-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_frame_navigation_respects_visibility_and_minibuffers() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar delete-frame-choose-selected)
      (defun qa-frame-navigation-run ()
        (condition-case err
            (let* ((first (selected-frame))
                   (hidden (make-frame '((visibility . nil))))
                   (skipped (make-frame '((visibility . nil) (no-other-frame . t))))
                   (mini (minibuffer-window first))
                   (shared (make-frame (list '(visibility . nil) (cons 'minibuffer mini))))
                   (mini-only (make-frame '((visibility . nil) (minibuffer . only)))))
              (unless (and (equal (frame-list) (list mini-only shared skipped hidden first))
                           (equal (visible-frame-list) (list first))
                           (eq (next-frame first) shared)
                           (eq (previous-frame first) hidden)
                           (eq (next-frame shared) hidden)
                           (eq (next-frame first t) mini-only)
                           (eq (next-frame shared 'visible) first)
                           (eq (previous-frame shared 0) first)
                           (eq (next-frame first mini) shared)
                           (eq (previous-frame first mini) shared))
                (error "Frame movement ignored its order or filters"))
              (unless (equal (condition-case failure (delete-frame first) (error (cadr failure)))
                             "Attempt to delete the sole visible or iconified frame")
                (error "The only visible frame was not protected"))
              (select-frame hidden)
              (select-frame mini-only)
              (delete-frame mini-only t)
              (unless (eq (selected-frame) first)
                (error "Deleting a frame selected a hidden frame over a visible frame"))
              (mapc (lambda (frame) (delete-frame frame t)) (list shared skipped hidden))
              (let ((a (make-frame))
                    (b (make-frame))
                    (c (make-frame '((visibility . nil)))))
                (unless (and (equal (visible-frame-list) (list first a b))
                             (eq delete-frame-choose-selected 'mru))
                  (error "Visible frame order or default deletion policy differed"))
                (select-frame a)
                (select-frame c)
                (delete-frame c t)
                (unless (eq (selected-frame) a)
                  (error "Deletion lost the most recently used visible frame"))
                (let ((d (make-frame '((visibility . nil))))
                      (delete-frame-choose-selected nil))
                  (select-frame a)
                  (select-frame d)
                  (delete-frame d t)
                  (unless (eq (selected-frame) b)
                    (error "Deletion ignored the frame list when MRU selection was disabled")))
                (delete-frame b t)
                (delete-frame a t))
              (prin1 'native-frame-navigation-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-frame-navigation-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-frame-navigation-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit child frames; run under a descendant-aware guard"]
fn macos_child_frames_report_parents_and_close_with_their_parent() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-deleted-frames nil)
      (defun qa-record-deleted-frame (frame)
        (push frame qa-deleted-frames))
      (defun qa-check-child-minibuffer (initial share)
        (let* ((owner (make-frame (list '(visibility . nil) '(minibuffer . child-frame))))
               (window (minibuffer-window owner))
               (host (window-frame window))
               (borrower (when share
                           (make-frame (list '(visibility . nil) (cons 'minibuffer window))))))
          (unless (and (eq (frame-parent host) owner)
                       (eq (frame-root-frame host) owner)
                       (eq (frame-parameter owner 'minibuffer) window)
                       (eq (frame-parameter host 'minibuffer) 'only))
            (error "The requested child minibuffer frame was not installed"))
          (when share (make-frame-invisible host t))
          (select-frame owner)
          (delete-frame owner t)
          (unless (and (eq (selected-frame) initial)
                       (if share
                           (and (eq (frame-live-p host) 'ns)
                                (null (frame-parent host))
                                (eq (minibuffer-window borrower) window)
                                (frame-visible-p host))
                         (null (frame-live-p host))))
            (error "The child minibuffer was not closed or retained for its remaining frame"))
          (when share
            (delete-frame borrower t)
            (delete-frame host t))))
      (defun qa-child-frame-run ()
        (condition-case err
            (let* ((first (selected-frame))
                   (parent (make-frame '((visibility . nil))))
                   (child (make-frame (list '(visibility . nil) (cons 'parent-frame parent))))
                   (grandchild (make-frame (list '(visibility . nil) (cons 'parent-frame child))))
                   (before (make-frame (list '(visibility . nil) (cons 'delete-before parent))))
                   (invalid (make-frame '((visibility . nil) (parent-frame . invalid)))))
              (unless (and (eq (frame-parent child) parent)
                           (eq (frame-parent grandchild) child)
                           (eq (frame-root-frame grandchild) parent)
                           (frame-ancestor-p parent grandchild)
                           (not (frame-ancestor-p parent parent))
                           (not (frame-ancestor-p grandchild parent))
                           (null (frame-parameter invalid 'parent-frame)))
                (error "The frame ancestry or initial parent differed"))
              (unless (and (equal (condition-case failure
                                      (progn (set-frame-parameter child 'parent-frame 'invalid) nil)
                                    (error (cadr failure)))
                                  "Invalid ‘parent-frame’ frame parameter")
                           (eq (frame-parent child) parent))
                (error "An invalid live parent changed the frame"))
              (set-frame-parameter child 'parent-frame first)
              (unless (eq (frame-root-frame grandchild) first)
                (error "Reparenting did not update the descendant's root"))
              (set-frame-parameter child 'parent-frame parent)
              (add-hook 'delete-frame-functions #'qa-record-deleted-frame)
              (unwind-protect
                  (progn
                    (select-frame child)
                    (delete-frame parent t)
                    (unless (and (equal (reverse qa-deleted-frames) (list before grandchild child parent))
                                 (equal (mapcar #'frame-live-p (list parent child grandchild before invalid first))
                                        '(nil nil nil nil ns ns))
                                 (eq (selected-frame) first)
                                 (eq (condition-case failure (frame-parent child)
                                       (wrong-type-argument (cadr failure)))
                                     'frame-live-p))
                      (error "Frame deletion did not close the related frames in order")))
                (remove-hook 'delete-frame-functions #'qa-record-deleted-frame))
              (delete-frame invalid t)
              (qa-check-child-minibuffer first nil)
              (qa-check-child-minibuffer first t)
              (prin1 'native-child-frame-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-child-frame-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-child-frame-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames; run under a descendant-aware guard"]
fn macos_frames_retain_focus_redirection_and_selection_history() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-await-frame-focus (first target deadline)
        (if (and (eq (selected-frame) target) (eq (frame-focus-state target) t)
                 (not (eq (frame-focus-state first) t)))
            (progn
              (prin1 'native-frame-focus-ok #'external-debugging-output)
              (kill-emacs 42))
          (if (< (float-time) deadline)
              (run-at-time 0.1 nil #'qa-await-frame-focus first target deadline)
            (prin1 (list 'no-native-focus (frame-focus-state first) (frame-focus-state target))
                   #'external-debugging-output)
            (kill-emacs 43))))
      (defun qa-frame-focus-run ()
        (condition-case err
            (let* ((first (selected-frame))
                   (target (make-frame '((visibility . nil))))
                   (mini (make-frame '((minibuffer . only) (visibility . nil)))))
              (select-frame first)
              (redirect-frame-focus first target)
              (redirect-frame-focus target target)
              (unless (and (eq (frame-focus first) target) (eq (frame-focus target) target))
                (error "The explicit focus target was not retained"))
              (select-frame target)
              (select-frame mini 'norecord)
              (unless (and (eq (old-selected-frame) first)
                           (eq (last-nonminibuffer-frame) target)
                           (eq (selected-frame) mini))
                (error "The selected minibuffer changed the frame history"))
              (select-frame first)
              (redirect-frame-focus nil target)
              (delete-frame target t)
              (unless (and (eq (frame-focus first) target) (not (frame-live-p target)))
                (error "The recorded focus target lost its identity after deletion"))
              (redirect-frame-focus first nil)
              (unless (null (frame-focus first))
                (error "Clearing focus redirection retained the target"))
              (delete-frame mini t)
              (let ((fresh (make-frame '((visibility . nil)))))
                (select-frame first)
                (x-focus-frame fresh)
                (run-at-time 0.1 nil #'qa-await-frame-focus first fresh (+ (float-time) 10))))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-frame-focus-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-frame-focus-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens and restores AppKit frames; run under a descendant-aware guard"]
fn macos_undelete_restores_frame_id_and_window_layout() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-frame-id-error (id)
        (condition-case err
            (let ((frame (make-frame (list '(visibility . nil) (cons 'frame-id id)))))
              (delete-frame frame t)
              nil)
          (error (cadr err))))
      (defun qa-frame-undelete-run ()
        (condition-case err
            (progn
              (require 'frame)
              (undelete-frame-mode 1)
              (let* ((first (selected-frame))
                     (original (make-frame '((visibility . nil))))
                     (id (frame-id original))
                     (left (get-buffer-create "Fixture restore left"))
                     (right (get-buffer-create "Fixture restore right"))
                     (root (frame-root-window original))
                     (other (split-window root nil 'right)))
                (set-window-buffer root left)
                (set-window-buffer other right)
                (select-frame first)
                (delete-frame original t)
                (unless (equal (undelete-frame-id-index id) 1)
                  (error "The deleted frame was not saved under its ID"))
                (let ((restored (undelete-frame-by-id id)))
                  (unless (and (eq (frame-id restored) id)
                               (eq (frame-by-id id) restored)
                               (not (frame-live-p original))
                               (equal (mapcar #'window-buffer (window-list restored 'no-minibuf))
                                      (list left right)))
                    (error "Restoring the frame changed its ID or window layout"))
                  (unless (and (equal (qa-frame-id-error id) "Specified frame ID already in use")
                               (equal (qa-frame-id-error 987654) "Specified frame ID unassigned"))
                    (error "Frame creation accepted an unavailable ID"))
                  (let ((fresh (make-frame '((visibility . nil) (frame-id . wrong)))))
                    (unless (= (frame-id fresh) (1+ id))
                      (error "Restoring or rejecting a frame consumed the next ID"))
                    (delete-frame fresh t))))
              (prin1 'native-frame-undelete-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-frame-undelete-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-frame-undelete-ok"), "{stderr}");

    std::fs::write(
        fixture.0.join("early-init.el"),
        "(setq qa-early-frame-id (frame-id))\n\
         (add-hook 'before-init-hook (lambda () (setq qa-before-init-frame-id (frame-id))))\n",
    )
    .unwrap();
    let (_, stderr, status) = remacs_before_deadline(&[
        "--no-site-file",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        "(add-hook 'window-setup-hook (lambda () \
            (prin1 (list qa-early-frame-id qa-before-init-frame-id (frame-id) (window-system)) \
                   #'external-debugging-output) \
            (kill-emacs 42)))",
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(1 1 2 ns)"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to test window deletion rules; run under a descendant-aware guard"]
fn macos_window_deletability_respects_frame_and_side_window_rules() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-window-deletability-run ()
        (condition-case err
            (let* ((first (selected-frame))
                   (root (frame-root-window first))
                   (other (make-frame '((visibility . nil)))))
              (unless (null (window-deletable-p root))
                (error "A hidden frame made the visible frame deletable"))
              (make-frame-visible other)
              (unless (and (eq (window-deletable-p root) 'frame)
                           (null (window-deletable-p root t))
                           (let ((window-deletable-functions (list (lambda (&rest _) nil))))
                             (null (window-deletable-p root))))
                (error "Root-window deletion ignored the visibility or hook rules"))
              (let ((borrower (make-frame (list '(visibility . nil)
                                                (cons 'minibuffer (minibuffer-window first))))))
                (unless (null (window-deletable-p root))
                  (error "An unrelated frame still uses this frame's minibuffer"))
                (set-frame-parameter borrower 'parent-frame first)
                (unless (eq (window-deletable-p root) 'frame)
                  (error "The descendant should close together with the frame"))
                (delete-frame borrower t))
              (delete-frame other t)
              (select-frame first)
              (let ((side (display-buffer-in-side-window
                           (get-buffer-create "Fixture side window") '((side . left)))))
                (unless (and (eq (window-main-window first) root)
                             (null (window-deletable-p root t))
                             (eq (window-deletable-p side t) t))
                  (error "The side window displaced the main-window deletion rule"))
                (let* ((split (split-window root nil 'right))
                       (atom (window-parent root))
                       (third (split-window split nil 'right)))
                  (unless (eq (window-parent third) atom)
                    (error "An ordinary split did not reuse the main window combination"))
                  (window-make-atom atom)
                  (unless (and (eq (window-main-window first) atom)
                               (null (window-deletable-p split t))
                               (let ((ignore-window-parameters t))
                                 (eq (window-deletable-p split t) t)))
                    (error "The deletion check did not apply to the atomic window"))))
              (prin1 'native-window-deletability-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-window-deletability-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-deletability-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to test window deletion; run under a descendant-aware guard"]
fn macos_delete_window_honors_atomic_groups_and_selection_options() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-delete-window-action-run ()
    (condition-case err
        (let* ((first (selected-frame))
               (main (frame-root-window first))
               (side (display-buffer-in-side-window (get-buffer-create "Fixture side window")
                                                     '((side . left))))
               (main-result (condition-case e (delete-window main)
                              (error (list (car e) (string-prefix-p "Attempt to delete main window of frame" (cadr e))))))
               (rows (list (list 'main main-result (window-live-p main))))
               (extra (make-frame '((visibility . nil)))))
          (with-selected-frame extra
            (let* ((root (frame-root-window extra))
                   (split (split-window root nil 'right)))
              (set-window-parameter split 'delete-window (lambda (_window) 'handled))
              (push (list 'parameter (delete-window split) (window-live-p split)) rows)))
          (delete-frame extra t)
          (setq extra (make-frame '((visibility . nil))))
          (with-selected-frame extra
            (let* ((root (frame-root-window extra))
                   (right (split-window root nil 'right))
                   (lower (split-window right nil 'below))
                   (group (window-parent right)))
              (window-make-atom group)
              (select-window lower)
              (delete-window lower)
              (push (list 'atomic (window-live-p right) (window-live-p lower)
                          (eq (frame-root-window extra) root) (eq (selected-window) root)) rows)))
          (delete-frame extra t)
          (setq extra (make-frame '((visibility . nil))))
          (with-selected-frame extra
            (let* ((one (frame-root-window extra))
                   (two (split-window one nil 'right))
                   (three (split-window two nil 'right))
                   (delete-window-choose-selected 'mru))
              (set-window-buffer one (get-buffer-create "Fixture mru first"))
              (set-window-buffer two (get-buffer-create "Fixture mru second"))
              (set-window-buffer three (get-buffer-create "Fixture mru third"))
              (select-window three)
              (select-window one)
              (select-window two)
              (delete-window two)
              (push (list 'mru (eq (selected-window) one)
                          (eq (current-buffer) (window-buffer (selected-window)))) rows)))
          (delete-frame extra t)
          (setq extra (make-frame '((visibility . nil))))
          (with-selected-frame extra
            (let* ((one (frame-root-window extra))
                   (two (split-window one nil 'right))
                   (three (split-window two nil 'right))
                   (delete-window-choose-selected 'pos))
              (set-window-buffer one (get-buffer-create "Fixture pos first"))
              (set-window-buffer two (get-buffer-create "Fixture pos second"))
              (set-window-buffer three (get-buffer-create "Fixture pos third"))
              (select-window one)
              (select-window three)
              (select-window two)
              (delete-window two)
              (push (list 'pos (eq (selected-window) one)
                          (eq (current-buffer) (window-buffer (selected-window)))) rows)))
          (delete-frame extra t)
          (setq extra (make-frame '((visibility . nil))))
          (with-selected-frame extra
            (let* ((root (frame-root-window extra))
                   (leaf (split-window root nil 'right)))
              (window-make-atom (window-parent leaf))
              (push (list 'root-atom
                          (condition-case e (delete-window leaf) (error e))
                          (window-live-p leaf)) rows)))
          (delete-frame extra t)
          (unless (equal (reverse rows)
                         '((main (error t) t)
                           (parameter handled t)
                           (atomic nil nil t t)
                           (mru t t)
                           (pos t t)
                           (root-atom (error "Root of atomic window is root window of its frame") t)))
            (error "Unexpected window deletion result: %S" (reverse rows)))
          (prin1 'native-delete-window-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-delete-window-action-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-delete-window-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to sample window order; run under a descendant-aware guard"]
fn macos_window_cycles_and_preferences_respect_frame_scope() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-window-cycle-label (window labels)
    (or (cdr (assq window labels)) (and window 'other)))
  (defun qa-window-cycle-list (windows labels)
    (mapcar (lambda (window) (qa-window-cycle-label window labels)) windows))
  (defun qa-window-cycle-run ()
    (condition-case err
        (let* ((first (selected-frame))
               (a (frame-root-window first))
               (b (split-window a nil 'right))
               (second (make-frame '((visibility . nil))))
               (c (frame-root-window second))
               (d (split-window c 20 'right))
               (labels (list (cons a 'a) (cons b 'b) (cons c 'c) (cons d 'd)))
               rows)
          (select-window d)
          (select-window a)
          (push (list 'explicit (qa-window-cycle-list (window-list-1 a 'nomini second) labels)) rows)
          (push (list 'cycle (qa-window-cycle-list (window-list-1 b 'nomini t) labels)) rows)
          (push (list 'visible (qa-window-cycle-list (window-list-1 a 'nomini 'visible) labels)) rows)
          (push (list 'visible-or-iconified (qa-window-cycle-list (window-list-1 a 'nomini 0) labels)) rows)
          (push (list 'hidden-excluded (qa-window-cycle-list
                    (list (next-window b 'nomini 'visible) (previous-window a 'nomini 'visible)) labels)) rows)
          (push (list 'rank (qa-window-cycle-list
                    (list (get-mru-window second) (get-lru-window second) (get-largest-window second)) labels)) rows)
          (set-window-dedicated-p d t)
          (push (list 'dedicated (qa-window-cycle-list
                    (list (get-mru-window second) (get-mru-window second t)
                          (get-largest-window second) (get-largest-window second t)) labels)) rows)
          (set-window-parameter d 'no-other-window t)
          (push (list 'no-other (qa-window-cycle-list
                    (list (get-mru-window second t nil t) (get-largest-window second t nil t)
                          (let ((ignore-window-parameters t)) (get-mru-window second t nil t))) labels)) rows)
          (push (list 'selected-excluded (qa-window-cycle-list
                    (list (get-mru-window first nil t) (get-lru-window first nil t)) labels)) rows)
          (let* ((third (make-frame '((visibility . nil))))
                 (wide (frame-root-window third)))
            (select-window wide)
            (select-window a)
            (push (list 'full-width (eq (get-lru-window t) wide)
                        (eq (get-lru-window 'visible) b)) rows)
            (delete-frame third t))
          (delete-frame second t)
          (unless (equal (reverse rows)
                         '((explicit (c d))
                           (cycle (b c d a))
                           (visible (a b))
                           (visible-or-iconified (a b))
                           (hidden-excluded (a b))
                           (rank (d c d))
                           (dedicated (c d c d))
                           (no-other (c d d))
                           (selected-excluded (b b))
                           (full-width t t)))
            (error "Unexpected window order or choice: %S" (reverse rows)))
          (prin1 'native-window-cycle-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-window-cycle-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-cycle-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to exercise other-window; run under a descendant-aware guard"]
fn macos_other_window_honors_scope_and_window_parameters() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-other-window-label (window labels)
    (or (cdr (assq window labels)) (and window 'other)))
  (defun qa-other-window-check (name count scope labels)
    (let ((result (other-window count scope)))
      (list name (if (windowp result) (qa-other-window-label result labels) result)
            (qa-other-window-label (selected-window) labels))))
  (defun qa-other-window-run ()
    (condition-case err
        (let* ((first (selected-frame))
               (a (frame-root-window first))
               (b (split-window a nil 'right))
               (c (split-window b nil 'right))
               (second (make-frame '((visibility . nil))))
               (d (frame-root-window second))
               (labels (list (cons a 'a) (cons b 'b) (cons c 'c) (cons d 'd)))
               rows)
          (set-window-parameter b 'no-other-window t)
          (select-window a)
          (push (qa-other-window-check 'skip 1 nil labels) rows)
          (select-window a)
          (let ((ignore-window-parameters t))
            (push (qa-other-window-check 'ignore 1 nil labels) rows))
          (select-window c)
          (push (qa-other-window-check 'backward -1 nil labels) rows)
          (select-window c)
          (push (qa-other-window-check 'all-frames 1 t labels) rows)
          (select-window a)
          (set-window-parameter a 'other-window (lambda (count scope) (list 'handled count scope)))
          (push (qa-other-window-check 'parameter 7 t labels) rows)
          (set-window-parameter a 'other-window nil)
          (set-window-parameter a 'no-other-window t)
          (set-window-parameter c 'no-other-window t)
          (push (qa-other-window-check 'none 1 nil labels) rows)
          (set-window-parameter a 'no-other-window nil)
          (push (list 'interactive
                      (condition-case e
                          (list (other-window 1 nil t) (current-message))
                        (error (car e)))) rows)
          (push (list 'command (call-interactively #'other-window) (current-message)) rows)
          (delete-frame second t)
          (unless (equal (reverse rows)
                         '((skip nil c)
                           (ignore nil b)
                           (backward nil a)
                           (all-frames nil d)
                           (parameter (handled 7 t) a)
                           (none nil a)
                           (interactive (nil "No other window to select"))
                           (command nil "No other window to select")))
            (error "Unexpected other-window result: %S" (reverse rows)))
          (prin1 'native-other-window-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-other-window-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-other-window-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to exercise delete-other-windows; run under a descendant-aware guard"]
fn macos_delete_other_windows_keeps_protected_and_atomic_windows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-collapse-windows-run ()
    (condition-case err
        (let* ((frame (selected-frame))
               (main (frame-root-window frame))
               (side (display-buffer-in-side-window (get-buffer-create "Pinned pane")
                                                     '((side . left))))
               (right (split-window main nil 'right))
               rows)
          (set-window-parameter side 'no-delete-other-windows t)
          (push (condition-case failure
                    (delete-other-windows side)
                  (error failure)) rows)
          (delete-other-windows right)
          (push (list (window-live-p side) (window-live-p main)
                      (window-live-p right) (eq (selected-window) right)) rows)
          (let ((frame (make-frame '((visibility . nil)))))
            (with-selected-frame frame
              (let* ((one (frame-root-window frame))
                     (two (split-window one nil 'right))
                     (three (split-window two nil 'right)))
                (set-window-parameter two 'no-delete-other-windows t)
                (set-window-parameter one 'delete-other-windows
                                      (lambda (window) (eq window one)))
                (push (list (delete-other-windows one) (window-live-p three)) rows)
                (set-window-parameter one 'delete-other-windows nil)
                (delete-other-windows one)
                (push (mapcar #'window-live-p (list one two three)) rows)))
            (delete-frame frame t))
          (let ((frame (make-frame '((visibility . nil)))))
            (with-selected-frame frame
              (let* ((one (frame-root-window frame))
                     (two (split-window one nil 'right))
                     (three (split-window two nil 'below))
                     (atom (window-parent two)))
                (window-make-atom atom)
                (select-window three)
                (delete-other-windows three)
                (push (list (window-live-p one) (window-live-p two)
                            (window-live-p three) (eq (frame-root-window frame) atom)
                            (eq (selected-window) three)) rows)))
            (delete-frame frame t))
          (let ((frame (make-frame '((visibility . nil)))))
            (with-selected-frame frame
              (let* ((one (frame-root-window frame))
                     (two (split-window one nil 'right))
                     (three (split-window two nil 'below))
                     (subtree (window-parent two))
                     (buffer (get-buffer-create "Collapse lines"))
                     (offset (- (window-top-line three)
                                (window-top-line (frame-root-window frame))))
                     (root (frame-root-window frame)) expected)
                (set-window-buffer three buffer)
                (with-current-buffer buffer
                  (dotimes (_ 120) (insert "x\n"))
                  (goto-char (point-min))
                  (forward-line 80)
                  (set-window-start three (point))
                  (forward-line (- offset))
                  (setq expected (point)))
                (push (condition-case failure
                          (delete-other-windows-internal three one)
                        (error failure)) rows)
                (delete-other-windows-internal three subtree)
                (push (list (window-live-p one) (window-live-p two)
                            (eq (window-parent three) root) (eq (selected-window) three)
                            (eq (current-buffer) buffer) (= (window-start three) expected)) rows)))
            (delete-frame frame t))
          (unless (equal (reverse rows)
                         '((error "Cannot make side window the only window")
                           (t nil t t) (t t) (t t nil) (nil t t t t)
                           (error "Specified root is not an ancestor of specified window")
                           (t nil t t t t)))
            (error "Unexpected delete-other-windows result: %S" (reverse rows)))
          (prin1 'native-window-collapse-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-collapse-windows-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-collapse-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames and a minibuffer; run under a descendant-aware guard"]
fn macos_window_tree_and_parameter_search_respect_scope() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-window-parameter-tree-run ()
    (condition-case err
        (let* ((frame (selected-frame))
               (a (frame-root-window frame))
               (hidden (make-frame '((visibility . nil))))
               (d (frame-root-window hidden))
               (mini (minibuffer-window frame))
               (selected-on-create (eq (selected-window) d))
               (one (progn (select-window a)
                           (list (one-window-p t nil) (one-window-p t t)
                                 (one-window-p t 'visible) (one-window-p t hidden))))
               (b (split-window a nil 'right))
               (c (split-window b nil 'below))
               (group (window-parent b))
               (root (frame-root-window frame))
               (names (list (cons a 'a) (cons b 'b) (cons c 'c) (cons d 'd)
                            (cons root 'root) (cons group 'group) (cons mini 'mini))) rows)
          (push (cons 'one one) rows)
          (push (list 'created selected-on-create (frame-visible-p frame) (frame-visible-p hidden)) rows)
          (set-window-parameter b 'qa-tree-label (list 'is 1))
          (set-window-parameter c 'qa-tree-label 'third)
          (set-window-parameter group 'qa-tree-label 'group)
          (set-window-parameter mini 'qa-tree-label 'mini)
          (set-window-parameter d 'qa-tree-label 'hidden)
          (select-window c)
          (dolist (args '((nil nil) (t nil) (t t) (nil nomini)))
            (let (visited)
              (walk-window-tree (lambda (w) (push (cdr (assq w names)) visited))
                                frame (car args) (cadr args))
              (push (list 'walk args (reverse visited)) rows)))
          (dolist (args (list (list nil frame nil nil) (list nil frame t nil)
                              (list (list 'is 1) frame nil nil) (list 'mini frame nil t)
                              (list 'mini frame nil nil) (list nil hidden nil nil)))
            (push (list 'parameter (cdr (assq (apply #'window-with-parameter 'qa-tree-label args) names))) rows))
          (minibuffer-with-setup-hook
              (lambda ()
                (push (list 'active (minibuffer-window-active-p mini)
                            (cdr (assq (window-with-parameter 'qa-tree-label 'mini frame) names))) rows)
                (run-at-time 0.1 nil #'exit-minibuffer))
            (read-from-minibuffer "Window tree: "))
          (push (list 'bad-frame
                      (condition-case e (walk-window-tree #'ignore 5) (error e))
                      (condition-case e (window-with-parameter 'qa-tree-label nil 5) (error e))) rows)
          (delete-frame hidden t)
          (unless (equal (reverse rows)
                         '((one t nil t nil) (created t t nil)
                           (walk (nil nil) (a b c))
                           (walk (t nil) (root a group b c))
                           (walk (t t) (root a group b c mini))
                           (walk (nil nomini) (a b c))
                           (parameter b) (parameter group) (parameter b)
                           (parameter mini) (parameter nil) (parameter d)
                           (active t mini)
                           (bad-frame (wrong-type-argument frame-live-p 5)
                                      (wrong-type-argument frame-live-p 5))))
            (error "Unexpected window tree result: %S" (reverse rows)))
          (prin1 'native-window-tree-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-window-parameter-tree-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-tree-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames with side windows; run under a descendant-aware guard"]
fn macos_side_windows_keep_slots_sizes_and_restore_main_layout() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-side-toggle-summary (frame)
    (let (rows)
      (walk-window-tree
       (lambda (window)
         (push (list (buffer-name (window-buffer window))
                     (window-parameter window 'window-side)
                     (window-parameter window 'window-slot)
                     (window-dedicated-p window)
                     (window-parameter window 'no-delete-other-windows)) rows))
       frame nil 'nomini)
      (reverse rows)))
  (defun qa-side-toggle-run ()
    (condition-case err
        (let* ((frame (selected-frame))
               (main (frame-root-window frame))
               (a (get-buffer-create "Fixture main A"))
               (b (get-buffer-create "Fixture main B"))
               (left (get-buffer-create "Fixture left"))
               (bottom (get-buffer-create "Fixture bottom")) rows)
          (set-window-buffer main a)
          (push (list 'empty (condition-case failure
                                (window-toggle-side-windows frame)
                              (error failure))) rows)
          (display-buffer-in-side-window left '((side . left) (slot . -1)
               (window-parameters . ((no-delete-other-windows . t)))))
          (display-buffer-in-side-window bottom '((side . bottom) (slot . 2) (window-height . 7)))
          (let ((left-window (window-with-parameter 'window-side 'left frame))
                (bottom-window (window-with-parameter 'window-side 'bottom frame)))
            (push (list 'size
                        (and left-window
                             (= (window-total-width left-window)
                                (/ (window-total-width (frame-root-window frame)) 4)))
                        (and bottom-window (= (window-total-height bottom-window) 7))) rows))
          (push (list 'before (qa-side-toggle-summary frame)) rows)
          (push (list 'hide (condition-case failure
                               (progn (window-toggle-side-windows frame) 'ok)
                             (error failure))
                      (and (frame-parameter frame 'window-state) t)
                      (qa-side-toggle-summary frame)) rows)
          (when (and (frame-parameter frame 'window-state)
                     (not (window-with-parameter 'window-side nil frame)))
            (let ((new (split-window (frame-root-window frame) nil 'right)))
              (set-window-buffer new b)
              (select-window new))
            (push (list 'restore (condition-case failure
                                    (progn (window-toggle-side-windows frame) 'ok)
                                  (error failure))
                        (qa-side-toggle-summary frame)
                        (buffer-name (window-buffer (frame-selected-window frame)))) rows)
            (push (list 'hide-again (condition-case failure
                                       (progn (window-toggle-side-windows frame) 'ok)
                                     (error failure))
                        (qa-side-toggle-summary frame)) rows))
          (let ((frame (make-frame '((visibility . nil)))))
            (with-selected-frame frame
              (let* ((one (display-buffer-in-side-window left '((side . left) (slot . -2))))
                     (two (display-buffer-in-side-window bottom '((side . left) (slot . 2))))
                     (group (window-with-parameter 'window-side 'left frame t)))
                (push (list 'slots (window-valid-p group) (window-live-p group)
                            (eq (window-parent one) group) (eq (window-parent two) group)
                            (window-parameter one 'window-side) (window-parameter two 'window-side)
                            (window-parameter one 'window-slot) (window-parameter two 'window-slot)) rows)))
            (delete-frame frame t))
          (unless (equal (reverse rows)
                         '((empty (error "No side windows state found"))
                           (size t t)
                           (before (("Fixture left" left -1 side t)
                                    ("Fixture main A" nil nil nil nil)
                                    ("Fixture bottom" bottom 2 side nil)))
                           (hide ok t (("Fixture main A" nil nil nil nil)))
                           (restore ok (("Fixture left" left -1 side nil)
                                        ("Fixture main A" nil nil nil nil)
                                        ("Fixture main B" nil nil nil nil)
                                        ("Fixture bottom" bottom 2 side nil)) "Fixture main B")
                           (hide-again ok (("Fixture main A" nil nil nil nil)
                                           ("Fixture main B" nil nil nil nil)))
                           (slots t nil t t left left -2 2)))
            (error "Unexpected side window result: %S" (reverse rows)))
          (prin1 'native-side-windows-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-side-toggle-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-side-windows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to measure balanced pixel boundaries; run under a descendant-aware guard"]
fn macos_balance_windows_preserves_scope_and_fixed_sizes() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-native-balance-run ()
    (condition-case err
        (let* ((frame (selected-frame))
               (a (frame-root-window frame))
               (b (split-window a -26 'right))
               (c (split-window b -8 'below))
               (group (window-parent b))
               (windows (list a b c))
               (before (mapcar #'window-pixel-edges windows)))
          (select-window c)
          (unless (and (balance-windows a) (equal before (mapcar #'window-pixel-edges windows)))
            (error "Balancing a live window changed its siblings"))
          (let ((extent (window-pixel-height group)))
            (unless (and (balance-windows group)
                         (equal (car before) (window-pixel-edges a))
                         (= (window-pixel-height b) (/ (1+ extent) 2))
                         (= (window-pixel-height c) (/ extent 2))
                         (= (nth 3 (window-pixel-edges b)) (nth 1 (window-pixel-edges c)))
                         (= (+ (window-total-height b) (window-total-height c))
                            (window-total-height group)))
              (error "The balanced subtree does not fill its previous region")))
          (let ((extent (window-pixel-width (frame-root-window frame))))
            (unless (and (balance-windows frame)
                         (= (window-pixel-width a) (/ (1+ extent) 2))
                         (= (window-pixel-width b) (window-pixel-width c) (/ extent 2))
                         (= (nth 2 (window-pixel-edges a)) (car (window-pixel-edges b)))
                         (eq (selected-window) c))
              (error "Balancing the frame changed selection or left a gap")))
          (let ((frame (make-frame '((visibility . nil)))))
            (with-selected-frame frame
              (let* ((a (frame-root-window frame))
                     (b (split-window a -24 'right))
                     (buffer (get-buffer-create "Fixed balance width"))
                     (before (mapcar #'window-pixel-edges (list a b))))
                (set-window-buffer a buffer)
                (with-current-buffer buffer (setq-local window-size-fixed 'width))
                (unless (and (balance-windows)
                             (equal before (mapcar #'window-pixel-edges (list a b))))
                  (error "Balancing changed a fixed width"))))
            (delete-frame frame t))
          (dolist (pixelwise '(nil t))
            (let ((frame (make-frame '((visibility . nil))))
                  (window-resize-pixelwise pixelwise))
              (with-selected-frame frame
                (let* ((a (frame-root-window frame))
                       (b (split-window a -50 'right))
                       (c (split-window b -30 'right))
                       (d (split-window c -12 'right))
                       (width (window-pixel-width (frame-root-window frame)))
                       (fixed-width (window-pixel-width a))
                       (remainder (% (- width fixed-width) 3))
                       (unit (if pixelwise 1 (frame-char-width frame)))
                       (buffer (get-buffer-create "Fixed rounding slot")))
                  (set-window-buffer a buffer)
                  (with-current-buffer buffer (setq-local window-size-fixed 'width))
                  (unless (and (balance-windows)
                               (= (window-pixel-width a) (+ fixed-width (min remainder unit)))
                               (= (apply #'+ (mapcar #'window-pixel-width (list a b c d))) width)
                               (< (abs (- (window-normal-size a t) (/ (float fixed-width) width))) 1e-9))
                    (error "Balancing assigned spare pixels out of window order"))))
              (delete-frame frame t)))
          (prin1 'native-window-balance-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-balance-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-balance-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to apply pixel and character sizes; run under a descendant-aware guard"]
fn macos_window_resize_apply_preserves_native_pixels_when_applying_totals() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-native-resize-apply-run ()
    (condition-case err
        (let* ((frame (selected-frame))
               (a (frame-root-window frame))
               (b (split-window a -40 'right))
               (c (split-window b -18 'right))
               (root (frame-root-window frame))
               (mini (minibuffer-window frame))
               (windows (list a b c))
               (unit (frame-char-width frame))
               (pixels (window-pixel-width root))
               (cells (window-total-width root))
               (first (1- (* 25 unit)))
               (last (- pixels first first))
               (b-normal (window-normal-size b t))
               (before (mapcar #'window-pixel-edges windows)))
          (set-window-new-pixel root (1+ pixels))
          (set-window-new-pixel a first)
          (set-window-new-pixel b first)
          (set-window-new-pixel c (1+ last))
          (unless (and (null (window-resize-apply frame t))
                       (equal before (mapcar #'window-pixel-edges windows)))
            (error "An invalid root size changed the geometry"))
          (set-window-new-pixel root pixels)
          (set-window-new-pixel a 1)
          (set-window-new-pixel c (- pixels 1 first))
          (unless (and (null (window-resize-apply frame t))
                       (equal before (mapcar #'window-pixel-edges windows)))
            (error "An invalid leaf size changed the geometry"))
          (set-window-new-pixel a first)
          (set-window-new-pixel c last)
          (set-window-new-normal a 0.25)
          (set-window-new-normal c 0.50)
          (unless (and (window-resize-apply frame t)
                       (equal (mapcar #'window-pixel-width windows) (list first first last))
                       (equal (mapcar #'window-total-width windows)
                              (list (/ first unit) (/ first unit) (/ last unit)))
                       (= (window-left-column c) (/ (* 2 first) unit))
                       (= (nth 2 (window-pixel-edges a)) (car (window-pixel-edges b)))
                       (= (nth 2 (window-pixel-edges b)) (car (window-pixel-edges c)))
                       (= (window-normal-size a t) 0.25)
                       (= (window-normal-size b t) b-normal)
                       (= (window-normal-size c t) 0.50))
            (error "The pending pixel layout was applied incorrectly"))
          (let* ((pixel-edges (mapcar #'window-pixel-edges windows))
                 (a-cells (/ first unit))
                 (b-cells (1+ a-cells))
                 (c-cells (- cells a-cells b-cells)))
            (set-window-new-total root cells)
            (set-window-new-total mini cells)
            (set-window-new-total a a-cells)
            (set-window-new-total b b-cells)
            (set-window-new-total c c-cells)
            (unless (and (window-resize-apply-total frame t)
                         (equal (mapcar #'window-total-width windows) (list a-cells b-cells c-cells))
                         (equal pixel-edges (mapcar #'window-pixel-edges windows))
                         (= (window-normal-size c t) 0.50))
              (error "Applying character sizes changed the pixel layout")))
          (prin1 'native-window-resize-apply-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-resize-apply-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-resize-apply-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to move nested window edges; run under a descendant-aware guard"]
fn macos_adjust_window_trailing_edge_moves_only_the_requested_boundary() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-native-trailing-edge-run ()
    (condition-case err
        (let* ((a (frame-root-window))
               (b (split-window a -26 'right))
               (c (split-window b -8 'below))
               (windows (list a b c))
               (before (mapcar #'window-pixel-edges windows))
               (right (nth 2 (window-pixel-edges b)))
               (unit (frame-char-width))
               (x (nth 2 (window-pixel-edges a)))
               (y (nth 3 (window-pixel-edges b))))
          (set-window-new-pixel a 100)
          (unless (and (= (set-window-new-pixel a -5 t) 95)
                       (eq (condition-case failure
                               (set-window-new-pixel a -96 t)
                             (error (car failure))) 'args-out-of-range)
                       (= (window-new-pixel a) 95))
            (error "Pending pixel sizes did not accumulate or validate correctly"))
          (unless (and (equal (condition-case failure
                                  (adjust-window-trailing-edge c 1 t)
                                (error failure))
                              '(user-error "No window on the right of this one"))
                       (equal before (mapcar #'window-pixel-edges windows)))
            (error "Moving a frame edge changed the window layout"))
          (unless (and (adjust-window-trailing-edge a 3 t)
                       (= (nth 2 (window-pixel-edges a)) (+ x (* 3 unit)))
                       (= (car (window-pixel-edges b)) (car (window-pixel-edges c))
                          (nth 2 (window-pixel-edges a)))
                       (= (nth 2 (window-pixel-edges b)) right))
            (error "Moving the horizontal boundary did not resize the nested group"))
          (unless (and (adjust-window-trailing-edge b 1)
                       (= (nth 3 (window-pixel-edges b)) (+ y (frame-char-height)))
                       (= (nth 1 (window-pixel-edges c)) (nth 3 (window-pixel-edges b))))
            (error "Moving the nested vertical boundary left a gap"))
          (let ((window-resize-pixelwise t))
            (unless (and (adjust-window-trailing-edge a -3 t t)
                         (= (nth 2 (window-pixel-edges a)) (+ x (* 3 unit) -3)))
              (error "The requested pixel movement was rounded to columns")))
          (let ((minimum (window-min-size b t nil t)))
            (unless (and (adjust-window-trailing-edge a 500 t)
                         (= (window-pixel-width b) minimum)
                         (= (window-pixel-width c) minimum)
                         (= (nth 2 (window-pixel-edges c)) right))
              (error "An oversized movement did not stop at the minimum width")))
          (prin1 'native-window-trailing-edge-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-trailing-edge-run))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-trailing-edge-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame for window and minibuffer resizing; run under a descendant-aware guard"]
fn macos_resize_commands_keep_nested_windows_and_minibuffer_tiled() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-native-resize-commands ()
    (condition-case err
        (let* ((frame (selected-frame))
               (a (frame-root-window frame))
               (mini (minibuffer-window frame))
               (line (frame-char-height frame))
               (column (frame-char-width frame))
               (outer-height (window-pixel-height a))
               (original-mini-height (window-pixel-height mini))
               (resize-mini-windows nil))
          (unless (and (shrink-window 2)
                       (= (window-pixel-height mini) (+ original-mini-height (* 2 line)))
                       (= (window-pixel-height a) (- outer-height (* 2 line))))
            (error "Shrinking the full-height window did not grow its minibuffer"))
          (unless (and (adjust-window-trailing-edge a -3 nil t)
                       (= (window-pixel-height mini) (+ original-mini-height (* 2 line) 3))
                       (= (window-pixel-height a) (- outer-height (* 2 line) 3))
                       (= (window-pixel-top mini) (+ (window-pixel-top a) (window-pixel-height a))))
            (error "The minibuffer boundary did not preserve its exact pixel position"))
          (window--resize-reset frame)
          (let ((before (window-pixel-edges mini)))
            (set-window-new-pixel mini (1+ (window-pixel-height mini)))
            (unless (and (equal (condition-case failure (resize-mini-window-internal mini)
                                   (error failure))
                                '(error "Cannot resize mini window"))
                         (equal before (window-pixel-edges mini)))
              (error "An invalid minibuffer size changed the layout")))
          (adjust-window-trailing-edge a 1000 nil t)
          (unless (and (= (window-pixel-height mini) original-mini-height)
                       (= (window-pixel-height a) outer-height))
            (error "Minibuffer reduction did not stop at one line"))
          (let* ((b (split-window a -26 'right))
                 (c (split-window b -8 'below))
                 (width (window-pixel-width b))
                 (height (window-pixel-height b))
                 (resize-mini-windows t))
            (select-window b)
            (unless (and (enlarge-window-horizontally 3)
                         (= (window-pixel-width b) (window-pixel-width c) (+ width (* 3 column)))
                         (shrink-window 2)
                         (= (window-pixel-height b) (- height (* 2 line)))
                         (= (window-pixel-top c) (+ (window-pixel-top b) (window-pixel-height b))))
              (error "Resizing the selected window left a gap in its combination"))
            (let ((before (mapcar #'window-pixel-edges (list a b c)))
                  (this-command 'enlarge-window))
              (unless (and (eq (condition-case failure (enlarge-window 1000)
                                 (error (car failure))) 'user-error)
                           (equal before (mapcar #'window-pixel-edges (list a b c))))
                (error "An oversized interactive resize changed the layout"))))
          (prin1 'native-window-resize-commands-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-resize-commands))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-resize-commands-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame and requires an external supervisor"]
fn macos_window_dividers_bound_the_body_and_classify_fractional_coordinates() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
  (defun qa-native-divider-geometry ()
    (condition-case err
        (let* ((frame (selected-frame))
               (a (frame-root-window frame))
               (mini (minibuffer-window frame))
               (border (frame-internal-border-width frame))
               (cw (frame-char-width frame))
               (ch (frame-char-height frame)))
          (set-frame-parameter frame 'right-divider-width 6)
          (set-frame-parameter frame 'bottom-divider-width 6)
          (let* ((b (split-window a -26 'right))
                 (c (split-window a -8 'below))
                 (edges (window-pixel-edges a))
                 (x (/ (+ (- (car edges) border) 40.0) cw))
                 (y (/ (+ (- (nth 1 edges) border) 40.0) ch))
                 (right (/ (- (nth 2 edges) border 3.0) cw))
                 (bottom (/ (- (nth 3 edges) border 3.0) ch))
                 (mode-line (/ (- (nth 3 edges) border 11.0) ch))
                 (widths (mapcar (lambda (w) (list (window-right-divider-width w)
                                                  (window-bottom-divider-width w)))
                                 (list a b c mini))))
            (unless (and (equal widths '((6 6) (0 6) (6 6) (0 0)))
                         (eq (coordinates-in-window-p (cons right y) a) 'right-divider)
                         (eq (coordinates-in-window-p (cons x bottom) a) 'bottom-divider)
                         (eq (coordinates-in-window-p (cons right bottom) a) 'bottom-divider)
                         (eq (coordinates-in-window-p (cons x mode-line) a) 'mode-line)
                         (= (window-body-height a t)
                            (- (window-pixel-height a) (window-mode-line-height a) 6)))
              (error "Divider geometry or canonical coordinate classification is wrong")))
          (prin1 'native-window-divider-geometry-ok #'external-debugging-output)
          (kill-emacs 42))
      (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
  (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-divider-geometry))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-divider-geometry-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_posn_at_x_y_resolves_native_windows_and_decorations() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-native-posn-summary (position)
        (list (posn-window position) (posn-area position)
              (posn-x-y position) (posn-point position)))
      (defun qa-native-posn-run (frame a b)
        (condition-case err
            (let* ((edges (window-pixel-edges a))
                   (body (window-inside-pixel-edges a))
                   (other (window-inside-pixel-edges b))
                   (cw (frame-char-width frame))
                   (ch (frame-char-height frame))
                   (x (+ cw 2))
                   (y (+ ch 5))
                   (local (posn-at-x-y x y a))
                   (absolute (posn-at-x-y (+ (car body) x) (+ (nth 1 edges) y) frame))
                   (fringe (posn-at-x-y 3 y a t))
                   (margin (posn-at-x-y 12 y a t))
                   (header (posn-at-x-y 0 4 a))
                   (right (posn-at-x-y (1- (nth 2 edges)) (+ (nth 1 edges) y) frame))
                   (mode-y (- (nth 3 edges) (nth 1 edges) (window-bottom-divider-width a) 4))
                   (mode-first (posn-at-x-y 0 mode-y a t))
                   (mode (posn-at-x-y (1+ cw) mode-y a t))
                   (bottom (posn-at-x-y 25 (- (nth 3 edges) (nth 1 edges) 2) a t))
                   (sibling (posn-at-x-y (+ (car other) (* 2 cw) 2) (+ (nth 1 other) 8) frame))
                   (outside (posn-at-x-y 50000 20000 frame)))
              (unless (equal (qa-native-posn-summary local) (list a nil (cons x 5) 2))
                (error "Incorrect window-relative text position %S" local))
              (unless (equal local absolute)
                (error "Frame and window coordinates disagreed %S %S" local absolute))
              (unless (and (equal (qa-native-posn-summary fringe) (list a 'left-fringe '(3 . 5) 1))
                           (equal (qa-native-posn-summary margin) (list a 'left-margin '(12 . 5) 1))
                           (eq (posn-window header) a)
                           (eq (posn-area header) 'header-line)
                           (equal (posn-x-y header) (cons (- (car body) (car edges)) 4))
                           (equal (posn-actual-col-row header) (cons (/ (- (car body) (car edges)) cw) -1))
                           (equal (qa-native-posn-summary right)
                                  (list a 'right-divider (cons (- (nth 2 edges) (car edges) 1) y) 1))
                           (equal (posn-object-width-height right) (cons 3 ch))
                           (equal (qa-native-posn-summary mode) (list a 'mode-line (cons (1+ cw) mode-y) nil))
                           (= (car (posn-object-width-height mode-first)) (1+ cw))
                           (equal (posn-object-x-y mode) (cons 0 (- ch 4)))
                           (equal (posn-string mode) '("mode" . 1))
                           (> (cdr (posn-actual-col-row mode)) (/ (window-body-height a t) ch))
                           (eq (posn-area bottom) 'bottom-divider)
                           (= (posn-point bottom) (1+ (* 25 (cdr (posn-actual-col-row bottom)))))
                           (equal (qa-native-posn-summary sibling) (list b nil (cons (+ (* 2 cw) 2) 8) 3))
                           (equal outside (list frame nil '(50000 . 20000) 0)))
                (error "Incorrect native positions %S" (list fringe margin header right mode bottom sibling outside)))
              (unless (equal (condition-case failure
                                 (posn-at-x-y -2 0)
                               (wrong-type-argument failure))
                             '(wrong-type-argument wholenump -2))
                (error "Negative X accepted"))
              (prin1 'native-posn-at-xy-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-native-posn-setup ()
        (let* ((frame (selected-frame))
               (a (selected-window)))
          (set-frame-parameter frame 'vertical-scroll-bars nil)
          (set-frame-parameter frame 'right-divider-width 3)
          (set-frame-parameter frame 'bottom-divider-width 5)
          (let ((b (split-window a -26 'right))
                (buffer (get-buffer-create " *native-posn*")))
            (with-current-buffer buffer
              (dotimes (_ 80) (insert "0123456789 abcdefghijklm\n"))
              (goto-char 1)
              (setq-local header-line-format "header" mode-line-format "mode"))
            (set-window-buffer a buffer)
            (set-window-start a 1)
            (let ((other (get-buffer-create " *native-posn-other*")))
              (with-current-buffer other (insert "abcdefg\n") (goto-char 1))
              (set-window-buffer b other)
              (set-window-start b 1))
            (set-window-fringes a 9 11 t)
            (set-window-margins a 2 1)
            (redisplay t)
            (run-at-time 0.4 nil #'qa-native-posn-run frame a b))))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-posn-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-posn-at-xy-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_posn_at_x_y_reports_formatted_mode_line_strings() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-mode-line-source-position ()
        (condition-case err
            (let* ((window (selected-window))
                   (left "QA-LEFT") (right "QA-RIGHT")
                   (width (window-pixel-width window))
                   (y (- (window-pixel-height window) (window-bottom-divider-width window) 3))
                   (stride (max 1 (/ (frame-char-width) 2)))
                   (offsets nil))
              (set-window-margins window 3 4)
              (set-window-fringes window 8 10)
              (setq-local mode-line-format (list left 'mode-line-format-right-align right))
              (dolist (edge '(window right-margin right-fringe))
                (setq-local mode-line-right-align-edge edge)
                (force-mode-line-update t)
                (redisplay t)
                (let ((left-indices nil) (right-indices nil) (last nil) (x 0))
                  (while (< x width)
                    (let ((source (posn-string (posn-at-x-y x y window t))))
                      (cond ((eq (car-safe source) left)
                             (push (cdr source) left-indices))
                            ((eq (car-safe source) right)
                             (push (cdr source) right-indices)
                             (setq last x))))
                    (setq x (+ x stride)))
                  (unless (and (equal (sort (delete-dups left-indices) #'<) '(0 1 2 3 4 5 6))
                               (equal (sort (delete-dups right-indices) #'<) '(0 1 2 3 4 5 6 7)))
                    (error "Missing source positions for %s" edge))
                  (while (and (< (1+ last) width)
                              (eq (car-safe (posn-string (posn-at-x-y (1+ last) y window t))) right))
                    (setq last (1+ last)))
                  (push (- width 1 last) offsets)))
              (unless (and (= (- (nth 1 offsets) (nth 2 offsets)) (* 4 (frame-char-width)))
                           (= (- (nth 0 offsets) (nth 1 offsets)) 10))
                (error "Incorrect decorations for right alignment: %S" offsets))
              (erase-buffer)
              (insert "first row\nsecond row\n")
              (put-text-property 1 2 'display '(space :width (9) :height (40)))
              (goto-char 1)
              (let ((click (lambda () (car-safe (posn-string (posn-at-x-y 0 y window t))))))
                (dolist (compound '(t nil))
                  (setq-local mode-line-format (if compound (list "old display") "old display"))
                  (redisplay t)
                  (unless (equal (funcall click) "old display")
                    (error "Did not record the displayed mode line"))
                  (setq-local mode-line-format (if compound (list "new display") "new display"))
                  (window-line-height 0 window)
                  (unless (equal (funcall click) "old display")
                    (error "Measuring the buffer replaced the displayed mode line"))
                  (redisplay t)
                  (unless (equal (funcall click) "new display")
                    (error "Redisplay did not replace the previous mode line"))))
              (prin1 'native-mode-line-source-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.4 nil #'qa-mode-line-source-position))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-mode-line-source-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_position_visibility_tracks_text_and_partial_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-native-point-run (a b)
        (condition-case err
            (let* ((cw (frame-char-width))
                   (ch (frame-char-height))
                   (first (posn-at-point 1 a))
                   (other (posn-at-point nil b)))
              (unless (and (equal (pos-visible-in-window-p 1 a t) (list 0 ch))
                           (equal (posn-x-y first) '(0 . 0))
                           (equal (posn-object-width-height first) (cons cw ch))
                           (= (posn-point other) 6)
                           (equal (pos-visible-in-window-p nil b t) (list (* 5 cw) 0))
                           (equal (pos-visible-in-window-p t b t)
                                  (pos-visible-in-window-p 12 b t)))
                (error "Incorrect visible text position %S %S" first other))
              (set-window-hscroll a 2)
              (redisplay t)
              (unless (and (equal (pos-visible-in-window-p 1 a t) (list (* -2 cw) ch))
                           (pos-visible-in-window-p 1 a)
                           (null (posn-at-point 1 a))
                           (equal (posn-x-y (posn-at-point 4 a)) (cons cw 0)))
                (error "Incorrect horizontal visibility %S %S"
                       (pos-visible-in-window-p 1 a t) (posn-at-point 4 a)))
              (set-window-hscroll a 0)
              (set-window-vscroll a 5 t)
              (let ((partial (posn-at-point 1 a)))
                (unless (and (not (pos-visible-in-window-p 1 a))
                             (equal (pos-visible-in-window-p 1 a t) (list 0 ch 5 0 (- ch 5) 0))
                             (equal (posn-x-y partial) '(0 . 0))
                             (equal (posn-object-x-y partial) '(0 . 5)))
                  (error "Incorrect partly visible row %S %S"
                         (pos-visible-in-window-p 1 a t) partial)))
              (with-current-buffer (window-buffer a)
                (save-restriction
                  (let ((start (window-start a)))
                    (narrow-to-region
                     (save-excursion (goto-char start) (forward-line 1) (point))
                     (point-max))
                    (unless (and (< (window-start a) (point-min))
                                 (null (pos-visible-in-window-p (point-min) a t))
                                 (null (pos-visible-in-window-p t a t)))
                      (error "Window with an inaccessible start reported visible text %S"
                             (list (window-start a) (point-min)
                                   (pos-visible-in-window-p (point-min) a t)
                                   (pos-visible-in-window-p t a t)))))))
              (prin1 'native-posn-at-point-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-native-point-setup ()
        (let* ((a (selected-window))
               (b (split-window a -26 'right))
               (first (get-buffer-create " *native-point-first*"))
               (other (get-buffer-create " *native-point-other*")))
          (set-frame-parameter nil 'vertical-scroll-bars nil)
          (with-current-buffer first
            (dotimes (_ 25) (insert "0123456789 abcdefghijklm\n"))
            (goto-char 1)
            (setq-local header-line-format "position" truncate-lines t))
          (with-current-buffer other (insert "abcdefghijk") (goto-char 6))
          (set-window-buffer a first)
          (set-window-buffer b other)
          (set-window-start a 1)
          (set-window-start b 1)
          (set-window-point b 6)
          (set-window-fringes a 9 11 t)
          (set-window-margins a 2 1)
          (redisplay t)
          (run-at-time 0.4 nil #'qa-native-point-run a b)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-native-point-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-posn-at-point-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_scrollbar_changes_preserve_the_split_frame_text_width() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-scrollbar-original nil)
      (defvar qa-scrollbar-states
        '((vertical-scroll-bars nil -15 -8 -7)
          (vertical-scroll-bars left 0 0 0)
          (scroll-bar-width 21 6 6 0)
          (vertical-scroll-bars right 6 6 0)))
      (defun qa-scrollbar-widths (frame a b)
        (list (frame-width frame) (frame-pixel-width frame)
              (window-pixel-width a) (window-pixel-width b)))
      (defun qa-scrollbar-check (frame a b change)
        (condition-case err
            (let* ((actual (qa-scrollbar-widths frame a b))
                   (expected (cons (car qa-scrollbar-original)
                                   (cl-mapcar #'+ (cdr qa-scrollbar-original) (cddr change)))))
              (unless (and (equal actual expected)
                           (= (nth 2 (window-pixel-edges a))
                              (car (window-pixel-edges b))))
                (error "Scrollbar change %S returned %S instead of %S" change actual expected))
              (qa-scrollbar-step frame a b))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-scrollbar-step (frame a b)
        (if qa-scrollbar-states
            (let ((change (pop qa-scrollbar-states)))
              (set-frame-parameter frame (car change) (cadr change))
              (redisplay t)
              (run-at-time 0.5 nil #'qa-scrollbar-check frame a b change))
          (prin1 'native-scrollbar-split-width-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-scrollbar-setup ()
        (require 'cl-lib)
        (let* ((frame (selected-frame)) (a (selected-window)))
          (set-frame-parameter frame 'vertical-scroll-bars 'right)
          (set-frame-parameter frame 'scroll-bar-width 15)
          (let ((b (split-window a -26 'right)))
            (setq qa-scrollbar-original (qa-scrollbar-widths frame a b))
            (qa-scrollbar-step frame a b))))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-scrollbar-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-scrollbar-split-width-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "moves the native pointer temporarily; run under a descendant-aware guard"]
fn macos_pointer_warp_updates_native_and_lisp_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-check-pointer-warp ()
        (condition-case err
            (let* ((frame (selected-frame))
                   (original (mouse-absolute-pixel-position))
                   first second destination)
              (unwind-protect
                  (progn
                    (set-mouse-pixel-position frame 30 40)
                    (setq first (mouse-absolute-pixel-position))
                    (unless (equal (mouse-pixel-position) (cons frame '(30 . 40)))
                      (error "Incorrect first frame-relative position %S"
                             (mouse-pixel-position)))
                    (set-mouse-pixel-position frame 62 66)
                    (setq second (mouse-absolute-pixel-position))
                    (unless (and (equal (mouse-pixel-position) (cons frame '(62 . 66)))
                                 (= (- (car second) (car first)) 32)
                                 (= (- (cdr second) (cdr first)) 26))
                      (error "Incorrect native pointer movement %S"
                             (list first second (mouse-pixel-position))))
                    (set-mouse-absolute-pixel-position (car first) (cdr first))
                    (unless (equal (mouse-pixel-position) (cons frame '(30 . 40)))
                      (error "Incorrect frame-relative position after absolute warp %S"
                             (mouse-pixel-position)))
                    (setq destination
                          (make-frame '((name . "Pointer destination")
                                        (z-group . above)
                                        (no-accept-focus . t)
                                        (width . 22) (height . 10))))
                    (let ((target
                           (with-selected-frame destination
                             (set-mouse-pixel-position destination 30 40)
                             (mouse-absolute-pixel-position))))
                      (set-mouse-pixel-position frame 62 66)
                      (select-frame frame)
                      (raise-frame destination)
                      (unless (eq (car (frame-list-z-order)) destination)
                        (error "Unexpected AppKit frame order %S" (frame-list-z-order)))
                      (set-mouse-absolute-pixel-position (car target) (cdr target))
                      (unless (and (eq (selected-frame) frame)
                                   (equal (mouse-pixel-position)
                                          (cons destination '(30 . 40))))
                        (error "Incorrect frame under pointer after absolute warp %S"
                               (mouse-pixel-position)))))
                (when (frame-live-p destination) (delete-frame destination))
                (select-frame frame)
                (set-mouse-absolute-pixel-position (car original) (cdr original)))
              (prin1 'native-pointer-warp-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.5 nil #'qa-check-pointer-warp))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-pointer-warp-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "creates a second AppKit frame; run under a descendant-aware guard"]
fn macos_window_end_update_uses_the_target_frames_viewport() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-window-end-other-frame ()
        (condition-case err
            (let* ((primary (selected-frame))
                   (secondary (make-frame '((width . 32) (height . 9)
                                            (no-accept-focus . t))))
                   (window (frame-selected-window secondary))
                   (buffer (get-buffer-create " *qa-window-end*")))
              (with-current-buffer buffer
                (dotimes (_ 100) (insert "text\n")))
              (set-window-buffer window buffer)
              (select-frame primary)
              (set-window-point window (with-current-buffer buffer (point-max)))
              (set-window-start window 1)
              (let ((end (window-end window t)))
                (unless (and (eq (selected-frame) primary)
                             (= (window-start window) 1)
                             (< 1 end (with-current-buffer buffer (point-max))))
                  (error "Incorrect background window endpoint %S"
                         (list end (window-start window) (selected-frame)))))
              (set-window-point window 1)
              (redisplay t)
              (let ((recorded (window-end window)))
                (unless (< 1 recorded (with-current-buffer buffer (point-max)))
                  (error "Missing completed redisplay endpoint %S" recorded))
                (set-window-start window 31)
                (unless (= (window-end window) recorded)
                  (error "Changing the start lost the recorded endpoint %S"
                         (list recorded (window-end window))))
                (with-current-buffer buffer
                  (goto-char (point-max))
                  (insert "extra\n"))
                (unless (= (window-end window) (+ recorded 6))
                  (error "Editing lost the endpoint offset %S"
                         (list recorded (window-end window)))))
              (prin1 'native-window-end-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.5 nil #'qa-window-end-other-frame))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-window-end-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_line_height_uses_the_displayed_window_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-line-top nil)
      (defun qa-line-height-check (a b scrolled)
        (condition-case err
            (let* ((line (window-line-height 0 a))
                   (last (window-line-height -1 a))
                   (ch (frame-char-height))
                   (cw (frame-char-width))
                   (mode (window-line-height 'mode-line a))
                   (other (window-line-height nil b))
                   (dimensions (window-lines-pixel-dimensions a 2 4 t))
                   (leading (window-lines-pixel-dimensions a 2 4 t t t))
                   (other-dimensions (window-lines-pixel-dimensions b nil nil t))
                   (other-leading (window-lines-pixel-dimensions b 0 3 t t t))
                   (image-bottom (- 43 (if scrolled 5 0))))
              (unless (= baud-rate 38400)
                (error "Unexpected baud-rate for the NS terminal %S" baud-rate))
              (unless (and (= (car line) 43)
                           (= (nth 1 line) 0)
                           (equal other (list ch 1 ch 0))
                           (null (window-line-height 'header-line b))
                           (null (window-line-height 'mode-line b))
                           (null (window-line-height -999 a))
                           (equal last (window-line-height 999 a))
                           (= (+ (nth 2 last) (car last))
                              (- (window-pixel-height a) (car mode)))
                           (eq (condition-case failure
                                   (window-line-height 'invalid a)
                                 (wrong-type-argument (cadr failure)))
                               'fixnump))
                (error "Incorrect displayed line geometry %S" (list line last mode other)))
              (unless (and (equal (car dimensions) (cons (+ (* 15 cw) 28) image-bottom))
                           (equal (cadr dimensions) (cons (* 16 cw) (+ image-bottom ch)))
                           (equal (car leading) (cons 28 image-bottom))
                           (equal (car other-dimensions) (cons (* 13 cw) ch))
                           (equal (car other-leading) (cons (* 8 cw) ch))
                           (> (car (nth 1 other-leading)) cw)
                           (equal (nth 2 other-dimensions) (cons cw (* 3 ch)))
                           (equal (nth 3 other-dimensions) (cons (* 4 cw) (* 4 ch)))
                           (= (caar (last other-dimensions)) cw)
                           (= (length (window-lines-pixel-dimensions a nil nil t)) (nth 1 last))
                           (condition-case nil
                               (progn (window-lines-pixel-dimensions a -1 0 t) nil)
                             (args-out-of-range t)))
                (error "Incorrect rendered glyph dimensions %S"
                       (list dimensions leading other-dimensions other-leading)))
              (with-selected-window a
                (save-excursion
                  (let* ((expected (- (nth 1 last) (if (> (nth 3 last) 0) 1 0)))
                         (actual (move-to-window-line -1)))
                    (unless (and (= actual expected)
                                 (= (point) (+ (window-start) (* 16 expected))))
                      (error "Incorrect movement to last fully visible row %S"
                             (list scrolled expected actual (point)))))
                  (when scrolled
                    (unless (and (= (move-to-window-line 0) 1)
                                 (= (point) (+ (window-start) 16)))
                      (error "Movement to top selected a partially visible row %S" (point))))))
              (if scrolled
                  (progn
                    (unless (and (= (window-vscroll a t) 5)
                                 (= (nth 2 line) (- qa-line-top 5))
                                 (= (line-pixel-height) ch)
                                 (equal (window-line-height nil a)
                                        (list ch 3 (+ (- qa-line-top 5) 43) 0)))
                      (error "Incorrect scrolled line geometry %S %S" line (window-line-height nil a)))
                    (with-selected-window a
                      (set-window-scroll-bars a nil t 0 nil)
                      (redisplay t)
                      (let* ((observed nil)
                             (window-size-change-functions
                              (list (lambda (frame)
                                      (when (eq frame (window-frame a))
                                        (setq observed (window-body-height a t)))))))
                        (set-window-scroll-bars a nil t 11 'bottom)
                        (redisplay t)
                        (unless (equal observed (window-body-height a t))
                          (error "Size hook did not observe the changed text height %S"
                                 (list observed (window-body-height a t)))))
                      (let* ((edges (window-inside-pixel-edges))
                             (height (- (nth 3 edges) (nth 1 edges)))
                             (expected (/ (float height) (default-line-height))))
                        (unless (= (window-text-height a t) height)
                          (error "Text height and text bounds disagree under a horizontal scroll bar"))
                        (unless (= (window-screen-lines) expected)
                          (error "Screen line count includes the horizontal scroll bar %S"
                                 (list (window-screen-lines) expected)))))
                    (prin1 'native-line-height-ok #'external-debugging-output)
                    (kill-emacs 42))
                (setq qa-line-top (+ (car (window-line-height 'tab-line a))
                                     (car (window-line-height 'header-line a))))
                (unless (and (= (nth 2 line) qa-line-top)
                             (= (line-pixel-height) 43)
                             (equal (window-line-height nil a) (list 43 2 qa-line-top 0)))
                  (error "Incorrect image or decoration height %S" line))
                (set-window-point a 18)
                (set-window-vscroll a 5 t)
                (redisplay t)
                (run-at-time 0.5 nil #'qa-line-height-check a b t)))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-line-height-setup ()
        (let* ((a (selected-window))
               (b (split-window a -26 'right))
               (first (get-buffer-create " *native-line-first*"))
               (other (get-buffer-create " *native-line-other*")))
          (with-current-buffer first
            (dotimes (_ 55) (insert "0123456789 line\n"))
            (put-text-property 1 2 'display
              '(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='28' height='43'><rect width='28' height='43' fill='blue'/></svg>"))
            (setq-local header-line-format "head" tab-line-format "tab" mode-line-format "mode")
            (goto-char 1))
          (with-current-buffer other
            (insert "\twide\nWi\n\nend")
            (save-excursion
              (goto-char (point-min))
              (forward-line 1)
              (put-text-property (point) (line-end-position) 'face '(:family "Helvetica")))
            (setq-local tab-width 8)
            (setq-local header-line-format nil tab-line-format nil mode-line-format nil)
            (goto-char 7))
          (set-window-buffer a first)
          (set-window-buffer b other)
          (set-window-point b 7)
          (set-window-start a 1)
          (set-window-start b 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-line-height-check a b nil)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-line-height-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-line-height-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_arabic_wrapping_uses_ligature_advances() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-arabic-wrap-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((ch (frame-char-height))
                     (height (aref (font-info (font-at 1 window)) 3))
                     (body (window-body-width window t))
                     (rows (window-lines-pixel-dimensions window 0 1 t))
                     (end (pos-visible-in-window-p (point-max) window t)))
                (unless (and (equal rows (list (cons body height) (cons body (+ height ch))))
                             (equal (window-line-height 1 window) (list ch 1 height 0))
                             (= (nth 1 end) height))
                  (error "Incorrect Arabic line wrapping %S" (list rows end height)))
                (prin1 'native-arabic-wrap-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-arabic-wrap-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-arabic-wrap*")))
          (select-window window)
          (set-window-scroll-bars window 15 'right)
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'right-to-left
                        bidi-display-reordering t auto-composition-mode t
                        truncate-lines nil truncate-partial-width-windows nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (dotimes (_ 22) (insert "لا"))
            (insert "\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-arabic-wrap-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-arabic-wrap-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-arabic-wrap-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_mixed_direction_wrapping_preserves_source_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-mixed-wrap-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((height (aref (font-info (font-at 5 window)) 3))
                     (earlier (pos-visible-in-window-p 22 window t))
                     (later (pos-visible-in-window-p 28 window t))
                     (hit (posn-point (posn-at-point 28 window)))
                     (motion (mapcar (lambda (n)
                                       (save-excursion
                                         (goto-char 1)
                                         (list (vertical-motion n window) (point))))
                                     '(1 2 3 4)))
                     (width (window-body-width window t))
                     (rows (window-lines-pixel-dimensions window 0 1 t)))
                (unless (and (equal earlier (list 24 height))
                             (equal later (list (- width 7) 0))
                             (= hit 28)
                             (equal motion '((1 27) (2 55) (3 69) (3 72)))
                             (equal rows (list (cons width height)
                                               (cons (- width 2) (* 2 height)))))
                  (error "Incorrect mixed-direction wrapping %S"
                         (list earlier later hit motion rows)))
                (prin1 'native-mixed-wrap-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-mixed-wrap-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-mixed-wrap*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'left-to-right
                        bidi-display-reordering t auto-composition-mode t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "abc السلام عليكم abc السلام عليكم abc السلام عليكم abc السلام عليكم\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-mixed-wrap-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-mixed-wrap-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-mixed-wrap-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_mixed_direction_window_start_keeps_the_visual_row() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-mixed-scroll-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((start (window-start window))
                    (previous (pos-visible-in-window-p 22 window t))
                    (skipped (pos-visible-in-window-p 28 window t))
                    (following (pos-visible-in-window-p 34 window t))
                    (next-line (pos-visible-in-window-p 69 window t))
                    (hit (posn-point (posn-at-x-y 14 2 window))))
                (unless (and (= start 27) (null previous)
                             (equal skipped '(28 0)) (equal following '(28 0))
                             (equal next-line '(0 34))
                             (= hit 24))
                  (error "Incorrect mixed-direction window start %S"
                         (list start previous skipped following next-line hit)))
                (prin1 'native-mixed-scroll-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-mixed-scroll-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-mixed-scroll*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'left-to-right
                        bidi-display-reordering t auto-composition-mode t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "abc السلام عليكم abc السلام عليكم abc السلام عليكم abc السلام عليكم\nend")
            (goto-char 28))
          (set-window-start window 28)
          (set-window-point window 28)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-mixed-scroll-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-mixed-scroll-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-mixed-scroll-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_mixed_direction_scroll_commands_follow_visual_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-mixed-scroll-command-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((rows nil))
                (dolist (step '(1 1 -1 -1))
                  (if (> step 0) (scroll-up step) (scroll-down (- step)))
                  (redisplay t)
                  (push (list (window-start window) (window-point window)
                              (pos-visible-in-window-p (window-point window) window t))
                        rows))
                (unless (equal (nreverse rows)
                               '((27 68 (65 17)) (55 78 (63 17))
                                 (27 56 (61 17)) (1 38 (56 17))))
                  (error "Incorrect mixed-direction scroll commands %S" rows))
                (prin1 'native-mixed-scroll-commands-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-mixed-scroll-command-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-mixed-scroll-command*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'left-to-right
                        bidi-display-reordering t auto-composition-mode t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil
                        scroll-margin 0 scroll-preserve-screen-position 'always)
            (insert "abc السلام عليكم abc السلام عليكم abc السلام عليكم abc السلام عليكم\n")
            (insert (mapconcat (lambda (n) (format "following line %d" n))
                               (number-sequence 1 50) "\n"))
            (goto-char 40))
          (set-window-start window 1)
          (set-window-point window 40)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-mixed-scroll-command-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-mixed-scroll-command-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-mixed-scroll-commands-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_forced_window_start_resets_vscroll_at_redisplay() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-forced-start-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((target (save-excursion (goto-char 1) (forward-line 4) (point))))
                (dolist (style '((nil nil t 0) (nil nil nil 0) (nil t t 5)
                                 (nil t nil 5) (t nil t 5)))
                  (let ((noforce (nth 0 style)) (preserve (nth 1 style))
                        (scroll-first (nth 2 style)) (expected (nth 3 style)))
                    (set-window-point window target)
                    (when scroll-first (set-window-vscroll window 5 t preserve))
                    (set-window-start window target noforce)
                    (unless scroll-first (set-window-vscroll window 5 t preserve))
                    (unless (= (window-vscroll window t) 5)
                      (error "Vertical scroll changed before redisplay %S" style))
                    (redisplay t)
                    (unless (= (window-vscroll window t) expected)
                      (error "Incorrect vertical scroll after redisplay %S %S"
                             style (window-vscroll window t)))))
                (prin1 'native-forced-start-vscroll-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-forced-start-setup ()
        (let* ((window (selected-window))
               (buffer (get-buffer-create " *native-force-start*")))
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local make-cursor-line-fully-visible nil)
            (insert (mapconcat (lambda (n) (format "plain line %d" n))
                               (number-sequence 1 70) "\n"))
            (goto-char 1))
          (redisplay t)
          (run-at-time 0.5 nil #'qa-forced-start-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-forced-start-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-forced-start-vscroll-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_requested_window_start_controls_point_and_scroll_hooks() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-requested-start-hooks nil)
      (defun qa-requested-start-hook (window position)
        (push (list (eq window (selected-window)) position) qa-requested-start-hooks))
      (defun qa-requested-start-at-line (line)
        (save-excursion (goto-char 1) (forward-line line) (point)))
      (defun qa-requested-start-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (dolist (case '((19 1 nil 258 496 ((t 258)))
                              (19 1 t 1 14 ((t 1)))
                              (1 55 nil 14 244 ((t 14)))
                              (1 55 t 524 762 ((t 524)))
                              (5 8 nil 66 105 ((t 66)))
                              (5 8 t 66 105 nil)))
                (set-window-start window 1 t)
                (set-window-point window 1)
                (redisplay t)
                (let ((qa-requested-start-hooks nil))
                  (add-hook 'window-scroll-functions #'qa-requested-start-hook nil t)
                  (set-window-start window (qa-requested-start-at-line (nth 0 case)) (nth 2 case))
                  (set-window-point window (qa-requested-start-at-line (nth 1 case)))
                  (redisplay t)
                  (remove-hook 'window-scroll-functions #'qa-requested-start-hook t)
                  (let ((actual (list (window-start window) (window-point window)
                                      (nreverse qa-requested-start-hooks))))
                    (unless (equal actual (nthcdr 3 case))
                      (error "Incorrect requested window start %S %S" case actual)))))
              (prin1 'native-requested-start-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-requested-start-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-requested-start*")))
          (select-window window)
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local make-cursor-line-fully-visible nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert (mapconcat (lambda (n) (format "plain line %d" n))
                               (number-sequence 1 70) "\n"))
            (goto-char 1))
          (redisplay t)
          (run-at-time 0.5 nil #'qa-requested-start-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-requested-start-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-requested-start-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_vertical_motion_uses_native_pixels_and_rtl_order() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-native-motion-cases
        '((right-to-left "end\nwords\nfinal"
           ((1 1 1 9) (1 (0 . 0) 0 3) (1 (1.9 . 0) 0 2) (5 (1 . 0) 0 5)))
          (nil "السلام عليكم\nend\n\nend"
           ((1 1 1 16) (1 (1 . 0) 0 3) (1 (3.4 . 0) 0 6)))
          (left-to-right
           "abc السلام عليكم abc السلام عليكم abc السلام عليكم abc السلام عليكم\nend"
           ((1 (1.9 . 0) 0 2) (22 (1 . 0) 0 26) (22 (3.4 . 0) 0 22)
            (69 (1.9 . 0) 0 70)))))
      (defun qa-native-motion-check (window cases)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (dolist (case cases)
                (save-excursion
                  (goto-char (nth 0 case))
                  (let ((moved (vertical-motion (nth 1 case) window)))
                    (unless (equal (list moved (point)) (nthcdr 2 case))
                      (error "Incorrect native motion %S %S" case (list moved (point)))))))
              (qa-native-motion-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-native-motion-next (window)
        (if qa-native-motion-cases
            (let ((case (pop qa-native-motion-cases)))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (setq-local bidi-paragraph-direction (car case))
                (insert (nth 1 case))
                (goto-char 1))
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-native-motion-check window (nth 2 case)))
          (prin1 'native-pixel-motion-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-native-motion-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-pixel-motion*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-display-reordering t auto-composition-mode t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil))
          (qa-native-motion-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-native-motion-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-pixel-motion-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_vertical_motion_uses_automatic_composition_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-composed-motion-cases
        '(("אבגדה 👩‍💻 ABCDEFGHIJ tail\nend" right-to-left nil nil nil
           ((1 1 1 23) (1 2 2 12)))
          ("אבגדה é ABCDEFGHIJ tail\nend" right-to-left nil nil nil
           ((1 2 2 8) (7 0 0 8) (29 -1 -1 8)))
          ("ABC אבגדה é 👩‍💻 JKLMNOP tail\nend" left-to-right nil nil nil
           ((1 (2 . 1) 1 14) (12 0 0 13) (12 1 1 25) (12 -1 -1 1)))
          ("אבגדה 👩‍💻 ABCDEFGHIJ tail\nend" right-to-left nil "< " ">>"
           ((18 -2 -2 1) (18 -3 -1 1) (18 (0 . -2) -2 1)))
          ("PREV\nאבגדה 👩‍💻 ABCDEFGHIJ tail\nend" right-to-left nil "< " ">>"
           ((22 (0 . -2) -2 1)))
          ("אבגדה 👩‍💻 ABC DEF GHI J tail\nend" right-to-left t nil ">>"
           ((24 -2 -2 1)))))
      (defun qa-composed-motion-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (dolist (entry (nth 5 case))
                (goto-char (nth 0 entry))
                (let ((actual (list (vertical-motion (nth 1 entry) window) (point))))
                  (unless (equal actual (nthcdr 2 entry))
                    (error "Unexpected motion in shaped text %S %S %S" case entry actual))))
              (qa-composed-motion-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-composed-motion-next (window)
        (if qa-composed-motion-cases
            (let ((case (pop qa-composed-motion-cases)))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (setq-local bidi-paragraph-direction (nth 1 case) word-wrap (nth 2 case)
                            line-prefix (nth 3 case) wrap-prefix (nth 4 case))
                (insert (car case))
                (goto-char 1))
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-composed-motion-check window case))
          (prin1 'native-composed-motion-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-composed-motion-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-composed-motion*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil
                        bidi-display-reordering t auto-composition-mode t
                        truncate-partial-width-windows nil))
          (qa-composed-motion-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-composed-motion-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-composed-motion-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_rtl_wrapping_uses_native_visual_rows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-rtl-visual-rows-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((second-row (save-excursion
                                   (let ((moved (vertical-motion '(2 . 1) window)))
                                     (list moved (point)))))
                     (third-row (save-excursion
                                  (let ((moved (vertical-motion 2 window)))
                                    (list moved (point)))))
                     (newline (pos-visible-in-window-p 35 window t))
                     (fringe (posn-at-point 35 window)))
                (unless (and (= (window-body-width window t) 81)
                             (equal second-row '(1 13))
                             (equal third-row '(2 14))
                             (equal newline '(-1 31))
                             (equal (posn-x-y fringe) '(7 . 31))
                             (= (posn-point fringe) 31))
                  (error "Incorrect RTL mixed row geometry %S"
                         (list second-row third-row newline fringe)))
                (setq-local line-prefix "< " wrap-prefix ">>"))
              (redisplay t)
              (run-at-time 0.5 nil #'qa-rtl-prefix-rows-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-rtl-prefix-rows-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((line-start (posn-point (posn-at-x-y 80 2 window)))
                    (wrap-start (posn-point (posn-at-x-y 80 30 window)))
                    (motion (save-excursion
                              (goto-char 30)
                              (list (vertical-motion '(2 . 1) window) (point)))))
                (unless (equal (list line-start wrap-start motion) '(1 18 (1 38)))
                  (error "Incorrect RTL prefix geometry %S"
                         (list line-start wrap-start motion)))
                (setq-local line-prefix nil word-wrap t)
                (erase-buffer)
                (insert "ABCDEF אבגדה xyz 123 ו זחטיכ tail\nEND")
                (goto-char (point-min)))
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-rtl-word-rows-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-rtl-word-rows-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((padding (posn-at-x-y 0 2 window))
                    (continued-padding (posn-at-x-y 0 16 window))
                    (motion (save-excursion
                              (list (vertical-motion 2 window) (point)))))
                (unless (and (= (posn-point padding) 7)
                             (equal (posn-object-x-y padding) '(38 . 2))
                             (= (posn-point continued-padding) 20)
                             (equal (posn-object-x-y continued-padding) '(24 . 2))
                             (equal motion '(2 20)))
                  (error "Incorrect RTL word geometry %S"
                         (list padding continued-padding motion))))
              (prin1 'native-rtl-visual-rows-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-rtl-visual-rows-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-rtl-visual-rows*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'right-to-left bidi-display-reordering t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "ABCDEF אבגדה xy 123 uvw זחטיכ tail\nEND")
            (goto-char (point-min)))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-rtl-visual-rows-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-rtl-visual-rows-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-rtl-visual-rows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_ltr_mixed_wrapping_preserves_space_and_newline_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-ltr-mixed-wrap-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((space (pos-visible-in-window-p 13 window t))
                    (newline (pos-visible-in-window-p 35 window t))
                    (fringe (posn-at-point 35 window)))
                (unless (and (= (window-body-width window t) 81)
                             (equal space '(8 16))
                             (equal newline '(81 31))
                             (= (posn-point fringe) 35)
                             (equal (posn-x-y fringe) '(89 . 31))
                             (equal (posn-object-width-height fringe) '(0 . 15)))
                  (error "Incorrect LTR mixed row geometry %S" (list space newline fringe))))
              (setq-local wrap-prefix ">>" word-wrap t)
              (erase-buffer)
              (insert "ABCDEF אבגדה xyz 123 ו זחטיכ tail\nEND")
              (set-window-point window 1)
              (set-window-start window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-ltr-word-wrap-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-ltr-word-wrap-check (window)
        (condition-case failure
            (progn
              (let ((rewound (pos-visible-in-window-p 26 window t))
                    (neighbour (pos-visible-in-window-p 27 window t)))
                (unless (equal (list rewound neighbour (posn-point (posn-at-point 26 window)))
                               '((14 44) (21 43) 28))
                  (error "Incorrect LTR word-wrap position %S" (list rewound neighbour))))
              (with-current-buffer (window-buffer window)
                (setq-local wrap-prefix ">"))
              (set-window-fringes window 8 11)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-ltr-word-narrow-check window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-ltr-word-narrow-check (window)
        (condition-case failure
            (let ((rewound (pos-visible-in-window-p 29 window t))
                  (leading (pos-visible-in-window-p 22 window t)))
              (unless (and (= (window-body-width window t) 78)
                           (equal (list rewound leading (posn-point (posn-at-point 29 window)))
                                  '((7 44) (7 44) 22)))
                (error "Incorrect LTR word-wrap row height %S" (list rewound leading)))
              (prin1 'native-ltr-mixed-rows-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-ltr-mixed-wrap-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-ltr-mixed-rows*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'left-to-right bidi-display-reordering t
                        truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "ABCDEF אבגדה xy 123 uvw זחטיכ tail\nEND")
            (goto-char (point-min)))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-ltr-mixed-wrap-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-ltr-mixed-wrap-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-ltr-mixed-rows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_vertical_motion_replays_rows_across_split_tabs() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-tab-motion-sample (window cases)
        (with-current-buffer (window-buffer window)
          (mapcar (lambda (case)
                    (goto-char (car case))
                    (list (vertical-motion (cdr case) window) (point)))
                  cases)))
      (defun qa-tab-motion-with-column (window cases)
        (with-current-buffer (window-buffer window)
          (mapcar (lambda (case)
                    (goto-char (car case))
                    (list (vertical-motion (cadr case) window (nth 2 case)) (point)))
                  cases)))
      (defun qa-split-tab-motion-check (window)
        (let ((observed (qa-tab-motion-sample window '((1 . 2) (21 . -1) (22 . -2) (28 . 0)))))
          (unless (equal observed '((2 11) (-1 22) (-6 1) (-1 31)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 43)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local word-wrap t tab-width 8)
          (insert "first one\tsecond set\tthird segment\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-word-tab-motion-check window))
      (defun qa-word-tab-motion-check (window)
        (let ((observed (qa-tab-motion-sample window '((1 . 1) (7 . 1) (18 . -2) (28 . 2)))))
          (unless (equal observed '((1 7) (1 11) (-2 7) (1 39)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 44)))
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (setq-local line-prefix nil word-wrap nil)
          (insert "abc שלום\tdef עולם\tghi סוף\nend")
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-hinted-tab-motion-check window))
      (defun qa-hinted-tab-motion-check (window)
        (let ((observed (qa-tab-motion-with-column window '((9 2 5) (17 2 0) (17 1 2.25) (17 2 10)))))
          (unless (equal observed '((2 11) (2 20) (1 20) (2 21)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 45)))
        (let ((observed (qa-tab-motion-sample window '((3 2.25 . -1) (1 4.5 . 0) (1 6 . 2)))))
          (unless (equal observed '((0 3) (0 8) (2 18)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 46)))
        (with-current-buffer (window-buffer window)
          (setq-local word-wrap t)
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil #'qa-hinted-word-tab-motion-check window))
      (defun qa-hinted-word-tab-motion-check (window)
        (let ((observed (qa-tab-motion-with-column window
                          '((1 1 0) (3 2 0) (5 2 2.25) (17 2 5) (19 (2.25 . 1) 0)))))
          (unless (equal observed '((1 8) (2 17) (2 11) (2 25) (1 29)))
            (prin1 observed #'external-debugging-output)
            (kill-emacs 47)))
        (prin1 'split-tab-motion-ok #'external-debugging-output)
        (kill-emacs 42))
      (defun qa-split-tab-motion-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *split-tab-motion*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil tab-line-format nil header-line-format nil
                        truncate-lines nil truncate-partial-width-windows nil
                        bidi-paragraph-direction 'left-to-right
                        word-wrap nil tab-width 17 line-prefix "< " wrap-prefix ">>")
            (insert "\talpha bravo charlie\tomega\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-split-tab-motion-check window)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.5 nil #'qa-split-tab-motion-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("split-tab-motion-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_vertical_motion_starts_at_the_supplied_column() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-native-motion-cases
        '((left-to-right "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\nEND"
           ((4 1 2.25) (4 (2.25 . 0) 2.25) (4 (4.5 . 0) 2.25) (4 1 nil))
           ((1 13) (0 4) (0 6) (1 12)))
          (left-to-right "ABCDEF אבגדה xy 123 uvw זחטיכ tail\nEND"
           ((12 (2.25 . 0) 0) (12 (2.25 . 1) 2.25))
           ((0 10) (1 19)))
          (right-to-left "ABCDEF אבגדה xy 123 uvw זחטיכ tail\nEND"
           ((1 1 14) (8 (4.5 . 0) 0) (8 (2.25 . 0) 2.25))
           ((1 6) (0 12) (0 8)))
          (left-to-right "ABCDEFG\tHIJKLMN XYZ abcdefghij 123456789\nEND"
           ((1 1 2.25) (1 2 2.25) (8 1 14) (8 (2.25 . 1) 14))
           ((1 9) (2 16) (1 9) (1 9)))))
      (defun qa-native-motion-check (window case)
        (condition-case failure
            (let ((actual
                   (with-current-buffer (window-buffer window)
                     (mapcar (lambda (call)
                               (goto-char (nth 0 call))
                               (list (vertical-motion (nth 1 call) window (nth 2 call)) (point)))
                             (nth 2 case)))))
              (unless (equal actual (nth 3 case))
                (error "Incorrect motion from supplied column %S" actual))
              (qa-native-motion-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-native-motion-next (window)
        (if-let ((case (pop qa-native-motion-cases)))
            (let ((buffer (generate-new-buffer " *native-motion-column*")))
              (with-current-buffer buffer
                (setq-local bidi-paragraph-direction (car case) bidi-display-reordering t
                            truncate-lines nil truncate-partial-width-windows nil word-wrap nil
                            mode-line-format nil tab-line-format nil header-line-format nil)
                (insert (nth 1 case)))
              (set-window-buffer window buffer)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-native-motion-check window case))
          (prin1 'native-motion-column-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-native-motion-setup ()
        (let ((window (split-window (selected-window) -16 'right)))
          (select-window window)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (qa-native-motion-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-native-motion-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-motion-column-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_find_composition_uses_default_unicode_rules() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (require 'composite)
      (defun qa-unicode-composition-report (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((positions '(1 2 3 4 5 6 7 8 9 10))
                     (results
                      (mapcar (lambda (position)
                                (let* ((match (find-composition position nil nil t))
                                       (glyphs (nth 2 match)))
                                  (when (vectorp glyphs)
                                    (let ((glyph (aref glyphs 2)))
                                      (list (car match) (nth 1 match)
                                            (aref glyph 0) (aref glyph 1) (aref glyph 4))))))
                              positions)))
                (unless (equal results '(nil (2 4 0 1 7) (2 4 0 1 7) (2 4 0 1 7)
                                          nil nil (7 9 0 1 12) (7 9 0 1 12) (7 9 0 1 12) nil))
                  (error "Unexpected Unicode compositions %S" results))
                (prin1 'unicode-composition-query-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-unicode-composition-setup ()
        (let ((window (selected-window))
              (buffer (generate-new-buffer " *unicode-composition-query*")))
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local auto-composition-mode t bidi-paragraph-direction 'left-to-right)
            (insert "AéB\nAがB")
            (goto-char 1))
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.3 nil #'qa-unicode-composition-report window)))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.3 nil #'qa-unicode-composition-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("unicode-composition-query-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_pixel_size_uses_automatic_compositions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-automatic-pixel-size-report (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((sizes
                     (list (window-text-pixel-size window 1 4)
                           (window-text-pixel-size window 4 4 11)
                           (with-temp-buffer
                             (insert "AがB tail\nend")
                             (let ((buffer (current-buffer)))
                               (list (buffer-text-pixel-size buffer window)
                                     (eq buffer (current-buffer))))))))
                (unless (equal sizes '((23 . 20) (-12 . 20) ((61 . 29) t)))
                  (error "Unexpected automatic composition dimensions %S" sizes))
                (prin1 'automatic-composition-pixel-size-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-automatic-pixel-size-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (generate-new-buffer " *automatic-composition-pixel-size*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-margins window 0 0)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil
                        bidi-paragraph-direction 'left-to-right auto-composition-mode t
                        truncate-partial-width-windows nil)
            (insert "A👩‍💻B tail\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-automatic-pixel-size-report window)))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.5 nil #'qa-automatic-pixel-size-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("automatic-composition-pixel-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_redisplay_uses_automatic_composition_glyphs() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-automatic-composition-display-report (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((japanese (save-excursion (goto-char 1) (forward-line 1) (point)))
                     (emoji (save-excursion (goto-char 1) (forward-line 2) (point)))
                     (sizes (window-lines-pixel-dimensions window 0 3 t))
                     (inside-japanese (posn-at-point (+ japanese 2) window))
                     (inside-emoji (posn-at-point (+ emoji 2) window)))
                (unless (and (equal sizes '((63 . 14) (68 . 29) (72 . 49) (28 . 63)))
                             (equal (pos-visible-in-window-p (+ japanese 3) window t) '(19 15))
                             (equal (pos-visible-in-window-p (+ emoji 4) window t) '(23 33))
                             (= (posn-point inside-japanese) (+ japanese 3))
                             (= (posn-point inside-emoji) (+ emoji 4)))
                  (error "Unexpected automatic composition display %S"
                         (list sizes inside-japanese inside-emoji)))
                (prin1 'automatic-composition-redisplay-ok #'external-debugging-output)
                (kill-emacs 42)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-automatic-composition-display-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (generate-new-buffer " *automatic-composition-redisplay*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil
                        bidi-paragraph-direction 'left-to-right auto-composition-mode t
                        truncate-partial-width-windows nil)
            (insert "AéB tail\nAがB tail\nA👩‍💻B tail\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-automatic-composition-display-report window)))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.5 nil #'qa-automatic-composition-display-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("automatic-composition-redisplay-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a narrow AppKit window; run under a descendant-aware guard"]
fn macos_bidi_wrapping_keeps_automatic_composition_source_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-composed-bidi-check (window)
        (condition-case failure
            (let ((rows (window-lines-pixel-dimensions window 0 2 t))
                  (inside (posn-at-point 9 window))
                  (space (posn-at-point 10 window))
                  (next (pos-visible-in-window-p 11 window t))
                  (tail (pos-visible-in-window-p 24 window t)))
              (unless (and (equal rows '((81 . 20) (81 . 34) (81 . 48)))
                           (equal (pos-visible-in-window-p 9 window t) '(22 0))
                           (equal (posn-x-y inside) '(22 . 0))
                           (= (posn-point inside) 10)
                           (equal (posn-x-y space) '(22 . 4))
                           (equal next '(73 34))
                           (equal tail '(8 4)))
                (error "Unexpected bidi composition display %S" (list rows inside space next tail)))
              (with-current-buffer (window-buffer window)
                (setq-local word-wrap t wrap-prefix ">>"))
              (qa-composed-bidi-show window "אבגדה 👩‍💻 ABC DEF GHI J tail\nend"
                                     #'qa-composed-bidi-check-word-wrap))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-composed-bidi-check-word-wrap (window)
        (condition-case failure
            (let ((padding (posn-at-point 1 window)))
              (unless (and (= (posn-point padding) 1)
                           (equal (posn-object-width-height padding) '(16 . 20)))
                (error "Unexpected bidi word-wrap padding %S" padding))
              (with-current-buffer (window-buffer window)
                (setq-local word-wrap nil line-prefix "< "))
              (qa-composed-bidi-show window "אבגדה 👩‍💻 ABCDEFGHIJ tail\nend"
                                     #'qa-composed-bidi-check-prefix))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-composed-bidi-check-prefix (window)
        (condition-case failure
            (let ((leading (window-lines-pixel-dimensions window 4 4 t t t)))
              (unless (equal leading '((60 . 76)))
                (error "Unexpected prefix extent %S" leading))
              (prin1 'native-composed-bidi-rows-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-composed-bidi-show (window text report)
        (with-current-buffer (window-buffer window)
          (erase-buffer)
          (insert text)
          (goto-char 1))
        (set-window-start window 1)
        (set-window-point window 1)
        (redisplay t)
        (run-at-time 0.5 nil report window))
      (defun qa-composed-bidi-setup ()
        (let ((window (split-window (selected-window) -16 'right))
              (buffer (generate-new-buffer " *native-composed-bidi*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil
                        bidi-paragraph-direction 'right-to-left bidi-display-reordering t
                        auto-composition-mode t truncate-partial-width-windows nil))
          (qa-composed-bidi-show window "אבגדה 👩‍💻 ABCDEFGHIJ tail\nend" #'qa-composed-bidi-check)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-composed-bidi-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-composed-bidi-rows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_arabic_marks_preserve_native_row_and_caret_metrics() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-arabic-mark-cases
        '((right-to-left t "العَرَبِيَّة\nend" 53 19 ((11 -43 0) (13 -47 2)))
          (right-to-left nil "العَرَبِيَّة\nend" 54 17 ((11 -43 0) (13 -48 0)))
          (right-to-left t "َّ\nend" 8 19 ((2 -2 0)))
          (left-to-right t "abc العَرَبِيَّة abc\nend" 97 17 ((7 50 0) (8 50 0)))))
      (defun qa-arabic-mark-check (window case)
        (condition-case failure
            (let* ((rtl (eq (nth 0 case) 'right-to-left))
                   (body (window-body-width window t))
                   (expected-width (if rtl (- body (nth 3 case)) (nth 3 case)))
                   (actual (car (window-lines-pixel-dimensions window 0 0 t rtl rtl))))
              (unless (equal actual (cons expected-width (nth 4 case)))
                (error "Incorrect Arabic combining mark dimensions %S %S" case actual))
              (dolist (cursor (nth 5 case))
                (let ((point (pos-visible-in-window-p (nth 0 cursor) window t)))
                  (unless (equal point (list (+ (if rtl body 0) (nth 1 cursor)) (nth 2 cursor)))
                    (error "Incorrect Arabic combining mark position %S %S" cursor point))))
              (qa-arabic-mark-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-arabic-mark-next (window)
        (if qa-arabic-mark-cases
            (let ((case (pop qa-arabic-mark-cases)))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (setq-local bidi-paragraph-direction (nth 0 case) auto-composition-mode (nth 1 case))
                (insert (nth 2 case))
                (goto-char 1))
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-arabic-mark-check window case))
          (prin1 'native-arabic-mark-metrics-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-arabic-mark-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-arabic-marks*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-display-reordering t truncate-partial-width-windows nil
                        mode-line-format nil tab-line-format nil header-line-format nil))
          (qa-arabic-mark-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-arabic-mark-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-arabic-mark-metrics-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_find_composition_returns_arabic_glyph_strings() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-find-composition-check (window)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (string-match "a" "ba")
              (let* ((match (match-data)) (start (point))
                     (ligature (find-composition 1 nil nil t))
                     (inside (find-composition 2 nil nil t))
                     (after (find-composition 3 nil nil t))
                     (trailing (find-composition 4 nil nil t))
                     (forward (find-composition 4 22 nil t))
                     (string-result (find-composition 2 nil "العربية" t)))
                (unless (and (equal (list (car ligature) (cadr ligature)) '(1 3))
                             (equal (list (car forward) (cadr forward)) '(17 20))
                             (equal (list (car string-result) (cadr string-result)) '(0 7))
                             (= (aref (aref (nth 2 ligature) 2) 4) 6)
                             (eq (font-at 1 window) (font-at 2 window))
                             (eq (nth 2 ligature) (nth 2 inside))
                             (eq (nth 2 ligature) (nth 2 after))
                             (eq (nth 2 ligature) (nth 2 trailing))
                             (null (find-composition 3 9 nil t))
                             (null (find-composition 20 nil nil t))
                             (null (let ((auto-composition-mode nil)) (find-composition 1 nil nil t)))
                             (equal match (match-data)) (= start (point)))
                  (error "Incorrect automatic composition %S" (list ligature inside after forward string-result))))
              (prin1 'native-arabic-composition-query-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-find-composition-setup ()
        (let ((window (selected-window))
              (buffer (get-buffer-create " *native-composition-query*")))
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'right-to-left
                        bidi-display-reordering t auto-composition-mode t)
            (insert "لا abc العَرَبِيَّة\nالعربية\nend")
            (goto-char 1))
          (redisplay t)
          (run-at-time 0.5 nil #'qa-find-composition-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-find-composition-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-arabic-composition-query-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_hebrew_marks_preserve_composition_and_caret_positions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-hebrew-mark-cases
        '((right-to-left t "שָׁלוֹם abc\nשָׁלוֹם\nend" 62 ((2 -10 0) (3 -10 0))
           ((1 1 4) (5 5 7)))
          (right-to-left nil "שָׁלוֹם abc\nend" 65 ((2 -10 0) (3 -11 0)) nil)
          (right-to-left t "ָׁ\nend" 22 ((2 -7 0)) ((1 1 2) (2 2 3)))
          (left-to-right t "abc שָׁלוֹם abc\nend" 90 ((6 46 0) (7 46 0))
           ((5 5 8) (9 9 11)))))
      (defun qa-hebrew-mark-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((rtl (eq (nth 0 case) 'right-to-left))
                     (body (window-body-width window t))
                     (expected (if rtl (- body (nth 3 case)) (nth 3 case)))
                     (dimensions (car (window-lines-pixel-dimensions window 0 0 t rtl rtl))))
                (unless (equal dimensions (cons expected 15))
                  (error "Incorrect Hebrew combining mark dimensions %S %S" case dimensions))
                (dolist (cursor (nth 4 case))
                  (let ((coords (pos-visible-in-window-p (nth 0 cursor) window t)))
                    (unless (equal coords (list (+ (if rtl body 0) (nth 1 cursor)) (nth 2 cursor)))
                      (error "Incorrect Hebrew combining mark coordinates %S %S" cursor coords))))
                (dolist (query (nth 5 case))
                  (let ((composition (find-composition (car query) nil nil t)))
                    (unless (equal (list (car composition) (cadr composition)) (cdr query))
                      (error "Incorrect Hebrew composition %S %S" query composition))))
                (when (and (eq (nth 0 case) 'right-to-left) (equal (nth 3 case) 62))
                  (let* ((first (nth 2 (find-composition 1 nil nil t)))
                         (second (nth 2 (find-composition 5 nil nil t))))
                    (unless (and (eq first (nth 2 (find-composition 2 nil nil t)))
                                 (= (aref (aref first 2) 3) 633)
                                 (= (aref (aref second 2) 3) 1308)
                                 (null (find-composition 11 nil nil t)))
                      (error "Incorrect cached Hebrew glyphs %S %S" first second)))))
              (qa-hebrew-mark-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-hebrew-mark-next (window)
        (if qa-hebrew-mark-cases
            (let ((case (pop qa-hebrew-mark-cases)))
              (with-current-buffer (window-buffer window)
                (erase-buffer)
                (setq-local bidi-paragraph-direction (nth 0 case) auto-composition-mode (nth 1 case))
                (insert (nth 2 case))
                (goto-char 1))
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-hebrew-mark-check window case))
          (prin1 'native-hebrew-mark-metrics-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-hebrew-mark-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-hebrew-marks*")))
          (select-window window)
          (set-window-buffer window buffer)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (set-window-margins window 0 0)
          (with-current-buffer buffer
            (setq-local bidi-display-reordering t truncate-partial-width-windows nil
                        mode-line-format nil tab-line-format nil header-line-format nil))
          (qa-hebrew-mark-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-hebrew-mark-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-hebrew-mark-metrics-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_static_compositions_share_display_and_measurement_metrics() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-static-composition-cases
        '(("a漢b tail\nend" nil 12 14 54)
          ("abc tail\nend" 28450 12 16 54)
          ("abc tail\nend" "a漢" 12 14 54)
          ("abc tail\nend" (97 (tc . bc) 28450) 12 22 54)
          ("abc tail\nend" (97 (br . bl) 28450) 19 14 61)))
      (defun qa-static-composition-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((width (nth 2 case)) (height (nth 3 case)) (row-width (nth 4 case))
                     (dimensions (window-lines-pixel-dimensions window 0 1 t))
                     (caret (posn-at-point 2 window))
                     (actual (list dimensions
                                   (pos-visible-in-window-p 2 window t)
                                   (pos-visible-in-window-p 4 window t)
                                   (posn-point caret) (posn-object-width-height caret)
                                   (window-text-pixel-size window)
                                   (window-text-pixel-size window 1 2)
                                   (window-text-pixel-size window 2 3)
                                   (window-text-pixel-size window 2 5)))
                     (expected (list (list (cons row-width height) (cons 28 (+ height 14)))
                                     (list width 0) (list width (- height 14)) 4 '(7 . 14)
                                     (cons (- row-width 7) (+ height 14))
                                     (cons width height) (cons 0 height) (cons 7 height))))
                (unless (equal actual expected)
                  (error "Incorrect static composition %S %S %S" case actual expected)))
              (qa-static-composition-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defvar qa-static-composition-buffer nil)
      (defun qa-static-composition-next (window)
        (if qa-static-composition-cases
            (let* ((case (pop qa-static-composition-cases))
                   (buffer (generate-new-buffer " *native-static-composition*")))
              (with-current-buffer buffer
                (setq-local bidi-paragraph-direction 'left-to-right
                            auto-composition-mode nil truncate-partial-width-windows nil
                            mode-line-format nil tab-line-format nil header-line-format nil)
                (insert (nth 0 case))
                (compose-region 1 4 (nth 1 case))
                (find-composition 1 nil nil t)
                (goto-char 1))
              (set-window-buffer window buffer)
              (when qa-static-composition-buffer (kill-buffer qa-static-composition-buffer))
              (setq qa-static-composition-buffer buffer)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-static-composition-check window case))
          (prin1 'native-static-composition-metrics-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-static-composition-setup ()
        (let ((window (split-window (selected-window) -26 'right)))
          (select-window window)
          (set-window-margins window 0 0)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (qa-static-composition-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-static-composition-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-static-composition-metrics-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_static_compositions_respect_display_boundaries() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-boundary-cases
        '(("abc\tZ\nend" 1 4 28450 left-to-right nil (70 . 16) ((5 56 2)) nil)
          ("xxxxxxxxxxxxxxxxxxxabc tail\nend" 20 23 28450 left-to-right nil (145 . 16)
           ((22 145 0) (23 0 16)) ((20 0 1 1 23) (22 0 22 1 29) (23 0 23 1 29)))
          ("xxxxxxxxxxxxxxxxxxxxxabc tail\nend" 22 25 (97 (br . bl) 28450) left-to-right t (166 . 14)
           ((22 147 0) (24 166 0) (30 166 0)) nil)
          ("abc tail\nend" 1 4 "\t\t" left-to-right nil (49 . 14) ((3 7 0)) nil)
          ("אבג xyz\nend" 1 4 "אב" right-to-left nil (0 . 15)
           ((1 -1 0) (2 -9 0) (4 -9 1) (5 -30 1)) nil)
          ("abc tail\nend" 1 4 (97 (br . bl) 28450) right-to-left nil (0 . 14)
           ((1 -50 0) (2 -43 0) (3 -36 0)) nil)
          ("abc\ndef tail\nend" 2 6 "漢" left-to-right nil (75 . 16)
           ((5 19 0) (6 19 2) (14 0 16)) ((5 0 5 1 14) (6 0 1 1 14)))))
      (defvar qa-boundary-buffer nil)
      (defun qa-boundary-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((base (if (eq (nth 4 case) 'right-to-left) (window-body-width window t) 0))
                     (dimensions (car (window-lines-pixel-dimensions window 0 0 t)))
                     (size (nth 6 case)))
                (unless (equal dimensions (cons (+ base (car size)) (cdr size)))
                  (error "Incorrect composition row dimensions %S %S" case dimensions))
                (dolist (point (nth 7 case))
                  (let ((actual (pos-visible-in-window-p (car point) window t)))
                    (unless (equal actual (list (+ base (nth 1 point)) (nth 2 point)))
                      (error "Incorrect composition caret %S %S %S" case point actual))))
                (dolist (move (nth 8 case))
                  (let ((actual (save-excursion
                                  (goto-char (car move))
                                  (list (vertical-motion 0 window) (point)
                                        (vertical-motion 1 window) (point)))))
                    (unless (equal actual (cdr move))
                      (error "Incorrect composition motion %S %S %S" case move actual)))))
              (qa-boundary-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-boundary-next (window)
        (if qa-boundary-cases
            (let* ((case (pop qa-boundary-cases))
                   (buffer (generate-new-buffer " *native-static-boundary*")))
              (with-current-buffer buffer
                (setq-local bidi-paragraph-direction (nth 4 case) truncate-lines (nth 5 case)
                            auto-composition-mode nil truncate-partial-width-windows nil
                            mode-line-format nil tab-line-format nil header-line-format nil)
                (insert (car case))
                (compose-region (nth 1 case) (nth 2 case) (nth 3 case))
                (goto-char 1))
              (set-window-buffer window buffer)
              (when qa-boundary-buffer (kill-buffer qa-boundary-buffer))
              (setq qa-boundary-buffer buffer)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-boundary-check window case))
          (prin1 'native-static-composition-boundaries-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-boundary-setup ()
        (let ((window (split-window (selected-window) -26 'right)))
          (select-window window)
          (set-window-margins window 0 0)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (qa-boundary-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-boundary-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-static-composition-boundaries-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_static_compositions_survive_display_string_placement() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-string-composition-cases
        '((display "a漢b" nil nil (47 . 28) (54 . 14) ((2 12 0) (10 0 14)))
          (display "abc" 28450 nil (42 . 28) (49 . 14) ((2 7 0)))
          (display "abc" "a漢" t (47 . 28) (54 . 14) ((4 12 0)))
          (display "abc" (97 (tc . bc) 28450) t (47 . 36) (54 . 22) ((4 12 0) (5 19 8)))
          (line-prefix "abc" (97 (tc . bc) 28450) t (68 . 44) (75 . 22) ((1 12 8) (10 12 30)))
          (before-string "abc" 28450 nil (63 . 28) (70 . 14) ((1 7 0) (10 0 14)))
          (after-string "abc" (97 (br . bl) 28450) t (75 . 28) (82 . 14) ((3 14 0) (4 40 0)))))
      (defvar qa-string-composition-buffer nil)
      (defun qa-string-composition-check (window case)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let ((whole (window-text-pixel-size window))
                    (first (car (window-lines-pixel-dimensions window 0 0 t))))
                (unless (and (equal whole (nth 4 case)) (equal first (nth 5 case)))
                  (error "Incorrect composition string dimensions %S %S %S" case whole first)))
              (dolist (caret (nth 6 case))
                (let ((actual (pos-visible-in-window-p (car caret) window t)))
                  (unless (equal actual (cdr caret))
                    (error "Incorrect composition string caret %S %S %S" case caret actual))))
              (qa-string-composition-next window))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-string-composition-next (window)
        (if qa-string-composition-cases
            (let* ((case (pop qa-string-composition-cases))
                   (buffer (generate-new-buffer " *native-display-composition*")))
              (with-current-buffer buffer
                (setq-local bidi-paragraph-direction 'left-to-right
                            auto-composition-mode nil truncate-partial-width-windows nil
                            mode-line-format nil tab-line-format nil header-line-format nil)
                (insert "XYZ tail\nend")
                (let ((kind (car case))
                      (displayed (compose-string (copy-sequence (nth 1 case)) nil nil (nth 2 case))))
                  (when (nth 3 case) (find-composition 0 nil displayed t))
                  (cond ((eq kind 'display) (put-text-property 1 4 'display displayed))
                        ((eq kind 'line-prefix) (setq-local line-prefix displayed))
                        (t (overlay-put (make-overlay 1 4) kind displayed))))
                (goto-char 1))
              (set-window-buffer window buffer)
              (when qa-string-composition-buffer (kill-buffer qa-string-composition-buffer))
              (setq qa-string-composition-buffer buffer)
              (set-window-start window 1)
              (set-window-point window 1)
              (redisplay t)
              (run-at-time 0.5 nil #'qa-string-composition-check window case))
          (prin1 'native-display-composition-strings-ok #'external-debugging-output)
          (kill-emacs 42)))
      (defun qa-string-composition-setup ()
        (let ((window (split-window (selected-window) -26 'right)))
          (select-window window)
          (set-window-margins window 0 0)
          (set-window-scroll-bars window 15 'right)
          (set-window-fringes window 8 8)
          (qa-string-composition-next window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-string-composition-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-display-composition-strings-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_arabic_row_dimensions_use_shaped_clusters() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-arabic-run-width (text font)
        (let* ((shaped (font-shape-gstring
                        (composition-get-gstring 0 (length text) font text) 'R2L))
               (width 0))
          (dotimes (index (- (length shaped) 2) width)
            (let* ((glyph (aref shaped (+ index 2)))
                   (adjustment (aref glyph 9)))
              (setq width (+ width (if adjustment (aref adjustment 2) (aref glyph 4))))))))
      (defun qa-arabic-rows-check (window rtl)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((font (font-at 5 window))
                     (height (aref (font-info font) 3))
                     (width (+ (* 6 (frame-char-width))
                               (qa-arabic-run-width "السلام" font)
                               (qa-arabic-run-width "عليكم" font)))
                     (rows (window-lines-pixel-dimensions window 0 1 t))
                     (expected-position (if rtl 10 8))
                     (inside (posn-at-point 9 window))
                     (expected (posn-at-point expected-position window)))
                (unless (and (equal (window-line-height 0 window) (list height 0 0 0))
                             (equal (car rows) (cons (if rtl (window-body-width window t) width) height))
                             (= (posn-point inside) expected-position)
                             (equal (posn-x-y inside) (posn-x-y expected)))
                  (error "Incorrect Arabic cluster geometry %S" (list width height rows inside)))
                (if rtl
                    (progn
                      (prin1 'native-arabic-cluster-size-ok #'external-debugging-output)
                      (kill-emacs 42))
                  (setq-local bidi-paragraph-direction 'right-to-left)
                  (force-window-update window)
                  (redisplay t)
                  (run-at-time 0.5 nil #'qa-arabic-rows-check window t))))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-arabic-rows-setup ()
        (let ((window (selected-window))
              (buffer (get-buffer-create " *native-arabic-clusters*")))
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'left-to-right
                        bidi-display-reordering t auto-composition-mode t
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "abc السلام عليكم\nend")
            (goto-char 1))
          (set-window-buffer window buffer)
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-arabic-rows-check window nil)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-arabic-rows-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-arabic-cluster-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_bidi_rows_use_native_glyph_sizes_and_paragraph_direction() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-bidi-size-check (window rtl)
        (condition-case failure
            (with-current-buffer (window-buffer window)
              (let* ((ch (frame-char-height))
                     (cw (frame-char-width))
                     (height (max ch (aref (font-info (font-at 1 window)) 3)))
                     (body (window-body-width window t))
                     (content (+ (car (window-text-pixel-size window 1 9 t)) cw))
                     (leading (aref (aref (font-get-glyphs (font-at 4 window) 4 5) 0) 4))
                     (rows (window-lines-pixel-dimensions window 0 1 t))
                     (first (window-lines-pixel-dimensions window 0 1 t t t))
                     (point-position (posn-at-point 1 window))
                     (x (car (posn-x-y point-position)))
                     (click (posn-at-x-y x 2 window)))
                (unless (and (equal (window-line-height 0 window) (list height 0 0 0))
                             (equal (window-line-height 1 window) (list ch 1 height 0))
                             (equal (car rows) (cons (if rtl body content) height))
                             (equal (car first) (cons (if rtl (- body content) leading) height))
                             (= (posn-point point-position) 1)
                             (= (posn-point click) 1)
                             (if rtl (= x (1- body)) (> x leading)))
                  (error "Incorrect bidirectional row geometry %S"
                         (list rtl height body content leading rows first point-position click)))
                (if rtl
                    (progn
                      (setq-local bidi-paragraph-direction 'left-to-right)
                      (force-window-update window)
                      (redisplay t)
                      (run-at-time 0.5 nil #'qa-bidi-size-check window nil))
                  (prin1 'native-bidi-row-size-ok #'external-debugging-output)
                  (kill-emacs 42))))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-bidi-size-setup ()
        (let ((window (selected-window))
              (buffer (get-buffer-create " *native-bidi-row-size*")))
          (with-current-buffer buffer
            (setq-local bidi-paragraph-direction 'right-to-left bidi-display-reordering t
                        mode-line-format nil tab-line-format nil header-line-format nil)
            (insert "שלום abc\nend")
            (goto-char 1))
          (set-window-buffer window buffer)
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-bidi-size-check window t)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-bidi-size-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-bidi-row-size-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_wrapped_rows_use_the_split_windows_pixel_width() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-row-width-stage (window buffer bare)
        (set-window-fringes window (if bare 0 8) (if bare 0 8))
        (set-window-scroll-bars window 15 (unless bare 'right))
        (let ((columns (- (window-body-width window) (if bare 1 0))))
          (with-current-buffer buffer
            (erase-buffer)
            (insert (make-string (+ (* columns 2) 3) ?a) "\nend")
            (goto-char 1))
          (set-window-start window 1)
          (set-window-point window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-row-width-check window buffer bare columns)))
      (defun qa-row-width-check (window buffer bare columns)
        (condition-case failure
            (let* ((cw (frame-char-width))
                   (ch (frame-char-height))
                   (first-width (* (+ columns (if bare 1 0)) cw))
                   (rows (window-lines-pixel-dimensions window 0 2 t))
                   (before (posn-x-y (posn-at-point columns window)))
                   (after (posn-x-y (posn-at-point (1+ columns) window))))
              (unless (and (equal rows (list (cons first-width ch)
                                             (cons first-width (* 2 ch))
                                             (cons (* 4 cw) (* 3 ch))))
                           (equal before (cons (* (1- columns) cw) 0))
                           (equal after (cons 0 ch)))
                (error "Incorrect wrapped row capacity %S" (list bare columns rows before after)))
              (if bare
                  (progn
                    (prin1 'native-wrapped-row-capacity-ok #'external-debugging-output)
                    (kill-emacs 42))
                (qa-row-width-stage window buffer t)))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-row-width-setup ()
        (let ((window (split-window (selected-window) -26 'right))
              (buffer (get-buffer-create " *native-row-capacity*")))
          (with-current-buffer buffer
            (setq-local truncate-lines nil truncate-partial-width-windows nil
                        mode-line-format nil header-line-format nil tab-line-format nil))
          (set-window-buffer window buffer)
          (select-window window)
          (qa-row-width-stage window buffer nil)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-row-width-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-wrapped-row-capacity-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_native_stretch_glyphs_set_row_dimensions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-stretch-row-check (window)
        (condition-case failure
            (let* ((cw (frame-char-width))
                   (ch (frame-char-height))
                   (height (car (window-line-height 0 window)))
                   (rows (window-lines-pixel-dimensions window 0 1 t))
                   (leading (window-lines-pixel-dimensions window 0 1 t t t))
                   (after (posn-at-point 2 window))
                   (inside (posn-at-x-y 8 5 window)))
              (unless (and (> height 30)
                           (equal (window-line-height 1 window) (list ch 1 height 0))
                           (equal rows (list (cons (+ 17 (* 4 cw)) height)
                                             (cons (+ (truncate (* 2.5 cw)) (* 3 cw)) (+ height ch))))
                           (equal (car leading) (cons 17 height))
                           (equal (pos-visible-in-window-p 2 window t) '(17 0))
                           (= (posn-point after) 2)
                           (equal (posn-x-y after) '(17 . 0))
                           (equal (posn-object-width-height after) (cons cw ch))
                           (= (posn-point inside) 1)
                           (equal (posn-object-x-y inside) '(8 . 5))
                           (equal (posn-object-width-height inside) '(17 . 30)))
                (error "Incorrect stretch glyph row geometry %S"
                       (list height rows leading after inside)))
              (prin1 'native-stretch-glyph-rows-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-stretch-row-setup ()
        (let ((window (selected-window))
              (buffer (get-buffer-create " *native-stretch-test*")))
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil)
            (insert "Xabc\naXc\nend")
            (put-text-property 1 2 'display '(space :width (17) :height (30) :ascent (2)))
            (put-text-property 7 8 'display '(space :relative-width 2.5))
            (goto-char 2))
          (set-window-buffer window buffer)
          (set-window-point window 2)
          (set-window-start window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-stretch-row-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-stretch-row-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-stretch-glyph-rows-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_native_row_geometry_accounts_for_face_boxes_and_font_sizes() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-styled-rows-check (window)
        (condition-case failure
            (let* ((ch (frame-char-height))
                   (cw (frame-char-width))
                   (boxed (window-line-height 0 window))
                   (large (window-line-height 1 window))
                   (plain (window-line-height 2 window))
                   (rows (window-lines-pixel-dimensions window 0 2 t))
                   (leading (window-lines-pixel-dimensions window 0 2 t t t)))
              (unless (and (equal boxed (list (+ ch 4) 0 0 0))
                           (> (car large) ch)
                           (equal (cddr large) (list (car boxed) 0))
                           (equal plain (list ch 2 (+ (car boxed) (car large)) 0))
                           (= (line-pixel-height) (car large))
                           (equal (car rows) (cons (+ (* 4 cw) 4) (car boxed)))
                           (equal (car leading) (cons (+ cw 4) (car boxed)))
                           (= (cdr (nth 1 rows)) (nth 2 plain)))
                (error "Incorrect styled row geometry %S"
                       (list boxed large plain rows leading (line-pixel-height))))
              (prin1 'native-styled-row-geometry-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 failure #'external-debugging-output) (kill-emacs 43))))
      (defun qa-styled-rows-setup ()
        (let ((buffer (get-buffer-create " *native-styled-rows*"))
              (window (selected-window)))
          (with-current-buffer buffer
            (setq-local mode-line-format nil header-line-format nil tab-line-format nil)
            (insert "Abc\nAbc\nAbc\nend")
            (put-text-property 1 2 'face '(:box (:line-width 2 :color "red")))
            (overlay-put (make-overlay 5 6) 'face '(:height 2.0))
            (goto-char 5))
          (set-window-buffer window buffer)
          (set-window-point window 5)
          (set-window-start window 1)
          (redisplay t)
          (run-at-time 0.5 nil #'qa-styled-rows-check window)))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.5 nil #'qa-styled-rows-setup))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-styled-row-geometry-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_fit_frame_preserves_the_other_text_dimension() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(run-at-time 0.5 nil
      (lambda ()
        (condition-case err
            (progn
              (delete-other-windows)
              (switch-to-buffer (get-buffer-create "fit frame probe"))
              (insert "short line\nsecond line\n")
              (let ((columns (frame-width)) (rows (frame-height)))
                (fit-frame-to-buffer nil 12 12 nil nil 'vertically)
                (run-at-time 0.5 nil
                  (lambda (columns rows)
                    (let ((actual (list (frame-width) (frame-height))))
                      (prin1 actual #'external-debugging-output)
                      (if (and (= (car actual) columns) (< (cadr actual) rows))
                          (let ((height (frame-text-height))
                                (width (* 36 (frame-char-width))))
                            (fit-frame-to-buffer nil nil nil 36 36 'horizontally)
                            (run-at-time 0.5 nil
                              (lambda (width height)
                                (let ((actual (list (frame-text-width) (frame-text-height))))
                                  (prin1 actual #'external-debugging-output)
                                  (kill-emacs (if (equal actual (list width height)) 42 43))))
                              width height))
                        (kill-emacs 43))))
                  columns rows)))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_window_cursor_info_reports_visible_bar() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(run-at-time 0.5 nil
      (lambda ()
        (condition-case err
            (progn
              (switch-to-buffer (get-buffer-create "cursor probe"))
              (insert "hello\nsecond line")
              (goto-char 1)
              (setq-local cursor-type '(bar . 3))
              (redisplay t)
              (let ((cursor (window-cursor-info)))
                (unless (and (vectorp cursor) (= (length cursor) 6)
                             (eq (aref cursor 0) 'bar) (= (aref cursor 3) 3)
                             (>= (aref cursor 1) 0)
                             (>= (aref cursor 2) 0) (> (aref cursor 4) 0)
                             (< 0 (aref cursor 5) (aref cursor 4)))
                  (error "Unexpected cursor %S" cursor))
                (forward-char 1)
                (redisplay t)
                (let ((next (window-cursor-info)))
                  (unless (and (vectorp next) (> (aref next 1) (aref cursor 1)))
                    (error "Cursor did not move right of %S: %S" cursor next)))
                (forward-line 1)
                (redisplay t)
                (let ((next (window-cursor-info)))
                  (unless (and (vectorp next) (> (aref next 2) (aref cursor 2)))
                    (error "Cursor did not move below %S: %S" cursor next))))
              (setq-local cursor-type 'box)
              (redisplay t)
              (let ((cursor (window-cursor-info)))
                (unless (and (vectorp cursor) (eq (aref cursor 0) 'box)
                             (> (aref cursor 3) 0))
                  (error "Unexpected box cursor %S" cursor)))
              (setq-local cursor-type nil)
              (redisplay t)
              (when (window-cursor-info) (error "Hidden cursor is still reported"))
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_redisplay_reveals_a_clipped_cursor_line_when_it_fits() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-cursor-scroll-cases
        '((text nil nil 5 t 0)
          (next-line nil t 5 t 5)
          (image 43 nil 5 t 0)
          (tall-image 1200 nil 400 t 400)
          (disabled nil nil 5 nil 5)
          (callback nil nil 5 ignore 5)))
      (defun qa-cursor-scroll-check (window state)
        (condition-case err
            (progn
              (unless (= (window-vscroll window t) (nth 5 state))
                (error "Unexpected vscroll for %S: %S" state (window-vscroll window t)))
              (qa-cursor-scroll-next window))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (defun qa-cursor-scroll-apply (window state)
        (set-window-vscroll window (nth 3 state) t)
        (redisplay t)
        (run-at-time 0.4 nil #'qa-cursor-scroll-check window state))
      (defun qa-cursor-scroll-next (window)
        (if qa-cursor-scroll-cases
            (let* ((state (pop qa-cursor-scroll-cases))
                   (height (nth 1 state))
                   (buffer (get-buffer-create (format " *cursor-scroll-%S*" (car state)))))
              (set-window-vscroll window 0 t)
              (with-current-buffer buffer
                (setq-local make-cursor-line-fully-visible (nth 4 state))
                (dotimes (_ 60) (insert "X line for scrolling\n"))
                (when height
                  (put-text-property
                   1 2 'display
                   (list 'image :type 'svg :data
                         (format "<svg xmlns='http://www.w3.org/2000/svg' width='28' height='%d'><rect width='28' height='%d' fill='blue'/></svg>"
                                 height height))))
                (goto-char 1)
                (when (nth 2 state) (forward-line 1)))
              (set-window-buffer window buffer)
              (set-window-start window 1)
              (redisplay t)
              (run-at-time 0.4 nil #'qa-cursor-scroll-apply window state))
          (prin1 'native-cursor-vscroll-ok #'external-debugging-output)
          (kill-emacs 42)))
      (add-hook 'window-setup-hook
                (lambda () (run-at-time 0.5 nil #'qa-cursor-scroll-next (selected-window)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-cursor-vscroll-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_startup_realizes_the_standard_face_specs() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-standard-face-check ()
        (condition-case err
            (let* ((frame (selected-frame))
                   (light (eq (frame-parameter frame 'background-mode) 'light))
                   (mode-box '(:line-width -1 :style released-button))
                   (inactive-box (list :line-width -1 :color (if light "grey75" "grey40") :style nil))
                   (selected (if light "grey75" "grey20"))
                   (inactive (if light "grey90" "grey30")))
              (unless
                  (and (not (memq nil (mapcar #'face-default-spec
                                             '(mode-line mode-line-active mode-line-inactive fringe
                                               window-divider vertical-border header-line tab-line))))
                       (eq (face-attribute 'mode-line-active :inherit frame) 'mode-line)
                       (eq (face-attribute 'mode-line-inactive :inherit frame) 'mode-line)
                       (equal (face-attribute 'mode-line-active :box frame t) mode-box)
                       (equal (face-attribute 'mode-line-inactive :box frame) inactive-box)
                       (equal (face-attribute 'mode-line-active :background frame t) selected)
                       (equal (face-attribute 'mode-line-inactive :background frame) inactive))
                (error "Standard face declarations are missing or unresolved"))
              (prin1 'native-standard-faces-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook (lambda () (run-at-time 0.4 nil #'qa-standard-face-check))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-standard-faces-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_native_font_list_applies_preferences_and_reuses_entities() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-font-order-styles (fonts)
        (mapcar (lambda (font)
                  (list (font-get font :weight) (font-get font :slant)))
                fonts))
      (defun qa-font-order-run ()
        (condition-case err
            (let* ((frame (selected-frame))
                   (spec (font-spec :family "Menlo"))
                   (prefer (font-spec :weight 'bold :slant 'italic))
                   (marker (list 'marker))
                   (initial (find-font spec frame)))
              (font-put initial :qa-list-marker marker)
              (garbage-collect)
              (let ((cached (find-font (font-spec :family "Menlo") frame)))
                (unless (and (eq cached initial)
                             (eq (font-get cached :qa-list-marker) marker))
                  (error "Equivalent queries did not reuse the font entity")))
              (internal-set-font-selection-order '(:width :height :weight :slant))
              (unless (equal (qa-font-order-styles (list-fonts spec frame 2 prefer))
                             '((bold italic) (bold normal)))
                (error "The preferred weight did not determine the list order"))
              (unless (equal (qa-font-order-styles (list (find-font spec frame)))
                             '((bold italic)))
                (error "Finding a font did not use the preferred catalog order"))
              (internal-set-font-selection-order '(:slant :weight :width :height))
              (unless (equal (qa-font-order-styles (list-fonts spec frame 2 prefer))
                             '((bold italic) (regular italic)))
                (error "Changing the font selection order did not affect the next listing"))
              (unless (and (null (list-fonts spec frame 0 'invalid))
                           (null (list-fonts spec frame -1))
                           (eq (condition-case failure
                                   (progn (list-fonts spec frame "2") nil)
                                 (wrong-type-argument (cadr failure)))
                               'fixnump)
                           (eq (condition-case failure
                                   (progn (list-fonts spec frame 1 'invalid) nil)
                                 (wrong-type-argument (cadr failure)))
                               'font-spec))
                (error "Invalid list-fonts arguments gave unexpected results"))
              (clear-font-cache)
              (unless (equal (qa-font-order-styles (list (find-font spec frame)))
                             '((bold italic)))
                (error "The active display lost its font ordering"))
              (prin1 'native-font-list-order-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-font-order-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-list-order-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_font_match_checks_names_sizes_and_script_coverage() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-native-font-match-run ()
        (condition-case err
            (let* ((entity (find-font (font-spec :family "Menlo" :weight 'normal)))
                   (opened (open-font entity 14))
                   (script-representative-chars
                    (append '((qa-match-all 65 66)
                              (qa-match-mixed 65 26085)
                              (qa-match-any . [65 26085])
                              (qa-match-empty . []))
                            script-representative-chars)))
              (unless (and (font-match-p (font-spec :family "Menlo") opened)
                           (not (font-match-p (font-spec :family "menlo") opened))
                           (font-match-p (font-spec :weight 'regular) opened)
                           (font-match-p (font-spec :dpi 144) opened)
                           (font-match-p (font-spec :size 14) opened)
                           (not (font-match-p (font-spec :size 14 :dpi 144) opened))
                           (not (font-match-p (font-spec :size 14.0) opened))
                           (font-match-p (font-spec :size 18) entity))
                (error "Font name or size matching ignored the descriptor fields"))
              (unless (and (font-match-p (font-spec :script 'qa-match-all) opened)
                           (not (font-match-p (font-spec :script 'qa-match-all) entity))
                           (not (font-match-p (font-spec :script 'qa-match-mixed) opened))
                           (font-match-p (font-spec :script 'qa-match-any) opened)
                           (not (font-match-p (font-spec :script 'qa-match-empty) opened))
                           (font-match-p (font-spec :script 'qa-no-known-representatives) opened)
                           (not (font-match-p (font-spec :lang 'ja) opened))
                           (not (font-match-p (font-spec :otf '(latn nil (liga))) opened)))
                (error "Font matching did not use the available glyphs and capabilities"))
              (prin1 'native-font-match-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-native-font-match-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-match-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame; run under a descendant-aware guard"]
fn macos_native_font_xlfd_can_fold_wildcards() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-native-xlfd-run ()
        (condition-case err
            (let* ((entity (find-font (font-spec :family "Menlo" :weight 'bold)))
                   (opened (open-font entity 16))
                   (names (list (font-xlfd-name entity) (font-xlfd-name entity t)
                                (font-xlfd-name opened) (font-xlfd-name opened t))))
              (unless (equal names
                             '("-*-Menlo-bold-normal-normal-*-*-*-*-*-m-0-iso10646-1"
                               "-*-Menlo-bold-normal-normal-*-m-0-iso10646-1"
                               "-*-Menlo-bold-normal-normal-*-16-*-*-*-m-0-iso10646-1"
                               "-*-Menlo-bold-normal-normal-*-16-*-m-0-iso10646-1"))
                (error "Unexpected native XLFD names: %S" names))
              (prin1 'native-font-xlfd-ok #'external-debugging-output)
              (kill-emacs 42))
          (error (prin1 err #'external-debugging-output) (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 0.3 nil #'qa-native-xlfd-run)
          (run-at-time 30 nil (lambda () (kill-emacs 44))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q",
        "--init-directory",
        fixture.0.to_str().unwrap(),
        "--eval",
        expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-font-xlfd-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame with a native tool bar; run under a descendant-aware guard"]
fn macos_tool_bar_resizes_the_native_view() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-title-height nil)
      (defvar qa-tool-height nil)
      (defun qa-tool-state ()
        (let* ((geometry (frame-geometry))
               (outer (cdr (assq 'outer-size geometry)))
               (title (cdr (assq 'title-bar-size geometry)))
               (tool (cdr (assq 'tool-bar-size geometry))))
          (list (frame-parameter nil 'tool-bar-lines)
                (frame-native-width) (frame-native-height) (frame-text-height)
                (cdr (assq 'tool-bar-external geometry))
                (cdr (assq 'tool-bar-position geometry))
                (car outer) (cdr outer) (cdr title) (car tool) (cdr tool))))
      (defun qa-tool-verify (steps deadline)
        (let* ((step (car steps)) (state (qa-tool-state))
               (width (nth 1 step)) (base-height (nth 2 step))
               (visible (> (car step) 0))
               (title (nth 8 state)) (tool (nth 10 state))
               (height (if visible base-height (- base-height (or qa-title-height 0))))
               (text-height (- height 4 (nth 3 step))))
          (when (and (null qa-title-height) (integerp title) (> title 0)
                     (integerp tool) (> tool 0) (eq (nth 4 state) t))
            (setq qa-title-height title qa-tool-height tool))
          (if qa-title-height
              (let ((expected (list (car step) width height text-height visible 'top width
                                    (+ height qa-title-height (if visible qa-tool-height 0))
                                    qa-title-height (if visible (- width 4) 0)
                                    (if visible qa-tool-height 0))))
                (cond
                 ((equal state expected)
                  (if (cdr steps)
                      (progn (eval (nth 4 (cadr steps)) t)
                             (run-at-time 0.1 nil #'qa-tool-verify (cdr steps) (+ (float-time) 10)))
                    (prin1 'native-tool-bar-ok #'external-debugging-output)
                    (kill-emacs 42)))
                 ((< (float-time) deadline)
                  (run-at-time 0.1 nil #'qa-tool-verify steps deadline))
                 (t (prin1 (list 'unexpected-tool-bar expected state) #'external-debugging-output)
                    (kill-emacs 43))))
            (if (< (float-time) deadline)
                (run-at-time 0.1 nil #'qa-tool-verify steps deadline)
              (prin1 (list 'no-native-tool-bar state) #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.1 nil #'qa-tool-verify
          '((1 595 508 0)
            (0 595 508 0 (set-frame-parameter nil 'tool-bar-lines 0))
            (1 595 508 0 (set-frame-parameter nil 'tool-bar-lines 1))
            (2 595 508 0 (set-frame-parameter nil 'tool-bar-lines 2))
            (2 595 508 16 (set-frame-parameter nil 'tab-bar-lines 1))
            (2 595 508 0 (set-frame-parameter nil 'tab-bar-lines 0))
            (2 835 688 0 (set-frame-font "Menlo-16"))
            (2 835 688 0
             (unless (condition-case err
                         (progn (set-frame-parameter nil 'tool-bar-position 'bottom) nil)
                       (error (string-match-p "Tool bar position must be" (error-message-string err))))
               (kill-emacs 44)))
            (0 835 688 0 (set-frame-parameter nil 'tool-bar-lines 0))
            (1 835 688 0 (set-frame-parameter nil 'tool-bar-lines 1)))
          (+ (float-time) 18)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("native-tool-bar-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit frame to check its zoom state; run under a descendant-aware guard"]
fn macos_hiding_tool_bar_preserves_the_zoomed_outer_frame() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-zoom-toolbar (steps normal workarea deadline)
        (let* ((step (car steps))
               (geometry (frame-geometry))
               (outer (cdr (assq 'outer-size geometry)))
               (title (cddr (assq 'title-bar-size geometry)))
               (toolbar (cddr (assq 'tool-bar-size geometry)))
               (state (list (frame-parameter nil 'fullscreen) outer toolbar
                            (frame-native-width) (frame-native-height)))
               (width (if (nth 1 step) (nth 2 workarea) (car normal)))
               (height (nth 3 workarea)))
          (cond
           ((and (eq (car state) (car step))
                 (equal outer (cons width height))
                 (eq (> toolbar 0) (nth 2 step))
                 (= (frame-native-width) width)
                 (= (+ (frame-native-height) title toolbar) height))
            (if (cdr steps)
                (progn
                  (eval (nth 3 (cadr steps)) t)
                  (run-at-time 0.1 nil #'qa-zoom-toolbar
                               (cdr steps) normal workarea (+ (float-time) 12)))
              (prin1 'zoomed-tool-bar-ok #'external-debugging-output)
              (kill-emacs 42)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-zoom-toolbar steps normal workarea deadline))
           (t (prin1 (list 'unexpected-zoomed-tool-bar step (cons width height) state)
                     #'external-debugging-output)
              (kill-emacs 43)))))
      (add-hook 'window-setup-hook
        (lambda ()
          (run-at-time 1 nil
            (lambda ()
              (let ((normal (cdr (assq 'outer-size (frame-geometry))))
                    (workarea (cdr (assq 'workarea (frame-monitor-attributes)))))
                (set-frame-parameter nil 'fullscreen 'fullheight)
                (run-at-time 0.1 nil #'qa-zoom-toolbar
                  '((fullheight nil t)
                    (nil nil nil (set-frame-parameter nil 'tool-bar-lines 0))
                    (maximized t t (progn (set-frame-parameter nil 'tool-bar-lines 1)
                                          (set-frame-parameter nil 'fullscreen 'maximized)))
                    (fullwidth t nil (set-frame-parameter nil 'tool-bar-lines 0))
                    (nil nil nil (set-frame-parameter nil 'fullscreen nil)))
                  normal workarea (+ (float-time) 12))))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("zoomed-tool-bar-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames to check window geometry; run under a descendant-aware guard"]
fn macos_frame_geometry_tracks_requests_and_hidden_windows() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-geometry-extent (edges)
        (cons (- (nth 2 edges) (nth 0 edges)) (- (nth 3 edges) (nth 1 edges))))
      (defun qa-geometry-check (frame width height label)
        (let* ((geometry (frame-geometry frame))
               (outer (cdr (assq 'outer-size geometry)))
               (title (cdr (cdr (assq 'title-bar-size geometry))))
               (tool (cdr (assq 'tool-bar-size geometry))))
          (unless (and (equal (cons (frame-native-width frame) (frame-native-height frame))
                              (cons width height))
                       (numberp title) (> title 0)
                       (equal (car tool) (- width 4)) (> (cdr tool) 0)
                       (equal outer (cons width (+ height title (cdr tool))))
                       (equal (qa-geometry-extent (frame-edges frame 'outer-edges)) outer)
                       (equal (qa-geometry-extent (frame-edges frame 'native-edges))
                              (cons width (+ height (cdr tool))))
                       (equal (qa-geometry-extent (frame-edges frame 'inner-edges))
                              (cons (- width 4) (- height 4))))
            (prin1 (list 'unexpected-frame-geometry label geometry) #'external-debugging-output)
            (kill-emacs 43))))
      (defun qa-geometry-settled (deadline)
        (let* ((measured (frame-parameter nil 'remacs--frame-geometry))
               (outer (cdr (assq 'outer-size measured)))
               (title (cdr (assq 'title-bar-size measured)))
               (tool (cdr (assq 'tool-bar-size measured))))
          (cond
           ((and (equal (car outer) 511) (> (or (cdr tool) 0) 0)
                 (= (- (cdr outer) (cdr title) (cdr tool)) 312))
            (qa-geometry-check nil 511 312 'settled)
            (set-frame-size nil 68 180)
            (qa-geometry-check nil 511 2524 'requested-large)
            (run-at-time 0.1 nil #'qa-geometry-large-settled (+ (float-time) 12)))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-geometry-settled deadline))
           (t (prin1 (list 'resize-did-not-settle measured) #'external-debugging-output)
              (kill-emacs 44)))))
      (defun qa-geometry-large-settled (deadline)
        (let* ((measured (frame-parameter nil 'remacs--frame-geometry))
               (outer (cdr (assq 'outer-size measured)))
               (title (cdr (assq 'title-bar-size measured)))
               (tool (cdr (assq 'tool-bar-size measured)))
               (height (and (consp outer) (consp title) (consp tool)
                            (- (cdr outer) (cdr title) (cdr tool)))))
          (cond
           ((and (integerp height) (> height 312) (= (frame-native-height) height))
            (qa-geometry-check nil 511 height 'settled-large)
            (prin1 'frame-geometry-ok #'external-debugging-output)
            (kill-emacs 42))
           ((< (float-time) deadline)
            (run-at-time 0.1 nil #'qa-geometry-large-settled deadline))
           (t (prin1 (list 'constrained-resize-did-not-settle measured
                           (frame-native-height)) #'external-debugging-output)
              (kill-emacs 46)))))
      (defun qa-geometry-resize ()
        (qa-geometry-check nil 595 508 'before-resize)
        (set-frame-size nil 68 22)
        (qa-geometry-check nil 511 312 'immediate-resize)
        (let ((hidden (make-frame '((width . 48) (height . 18) (visibility)))))
          (when (frame-visible-p hidden) (kill-emacs 45))
          (qa-geometry-check hidden 371 256 'new-hidden-frame)
          (delete-frame hidden t))
        (run-at-time 0.1 nil #'qa-geometry-settled (+ (float-time) 12)))
      (add-hook 'window-setup-hook
        (lambda ()
          (qa-geometry-check nil 595 508 'window-setup-hook)
          (run-at-time 0.3 nil #'qa-geometry-resize))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("frame-geometry-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit frames for shared minibuffer input; run under a descendant-aware guard"]
fn macos_frames_use_dedicated_and_shared_minibuffers() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defvar qa-minibuffer-host nil)
      (defvar qa-client-window nil)
      (defun qa-check (condition label)
        (unless condition
          (prin1 (list 'minibuffer-check-failed label) #'external-debugging-output)
          (kill-emacs 43)))
      (defun qa-type-in-minibuffer ()
        (qa-check (and (eq (selected-frame) qa-minibuffer-host)
                       (eq (selected-window) (frame-root-window qa-minibuffer-host))
                       (frame-visible-p qa-minibuffer-host)
                       (eq (active-minibuffer-window) (selected-window))
                       (eq (minibuffer-selected-window) qa-client-window)
                       (minibuffer-window-active-p (selected-window)))
                  'shared-input-location)
        (setq unread-command-events (append (string-to-list "shared input\r") unread-command-events)))
      (defun qa-check-minibuffer-frames ()
        (let* ((initial (selected-frame))
               (raw (x-create-frame '((minibuffer) (visibility) (width . 40) (height . 12))))
               (qa-minibuffer-host
                (make-frame '((minibuffer . only) (visibility) (width . 42) (height . 6))))
               (host-window (minibuffer-window qa-minibuffer-host))
               (client (make-frame `((minibuffer . ,host-window) (width . 50) (height . 20)))))
          (qa-check (and (eq (minibuffer-window raw) (minibuffer-window initial))
                         (eq (frame-parameter raw 'minibuffer) (minibuffer-window initial))
                         (not (window-minibuffer-p (frame-root-window raw)))
                         (= (frame-text-cols raw) 40) (= (frame-text-lines raw) 12))
                    'raw-default-minibuffer)
          (qa-check (and (eq (frame-parameter qa-minibuffer-host 'minibuffer) 'only)
                         (frame-parameter qa-minibuffer-host 'unsplittable)
                         (not (frame-visible-p qa-minibuffer-host))
                         (window-minibuffer-p host-window)
                         (eq host-window (frame-root-window qa-minibuffer-host))
                         (eq host-window (frame-selected-window qa-minibuffer-host))
                         (eq (window-frame (minibuffer-window client)) qa-minibuffer-host))
                    'dedicated-minibuffer)
          (qa-check (condition-case nil (progn (delete-frame qa-minibuffer-host t) nil) (error t))
                    'protect-shared-minibuffer)
          (with-selected-frame client
            (let ((qa-client-window (selected-window))
                  (minibuffer-setup-hook '(qa-type-in-minibuffer)))
              (qa-check (equal (read-from-minibuffer "Shared: ") "shared input") 'input)
              (qa-check (and (eq (selected-frame) client) (eq (selected-window) qa-client-window)
                             (= (minibuffer-depth) 0) (not (active-minibuffer-window)))
                        'restore-client)))
          (set-frame-parameter raw 'minibuffer host-window)
          (set-frame-parameter raw 'minibuffer nil)
          (qa-check (eq (minibuffer-window raw) host-window) 'keep-rebound-minibuffer)
          (delete-frame raw t)
          (delete-frame client t)
          (let ((replacement (x-create-frame '((minibuffer . only) (visibility)))))
            (setq default-minibuffer-frame qa-minibuffer-host)
            (delete-frame qa-minibuffer-host t)
            (qa-check (eq default-minibuffer-frame replacement) 'replace-default-host))
          (prin1 'shared-minibuffer-ok #'external-debugging-output)
          (kill-emacs 42)))
      (add-hook 'window-setup-hook
        (lambda () (run-at-time 0.2 nil #'qa-check-minibuffer-frames))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("shared-minibuffer-ok"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under tools/guarded_exec.py"]
fn macos_window_applies_command_line_parameters_before_user_init() {
    let fixture = FileArgumentFixture::new();
    std::fs::write(
        fixture.0.join("init.el"),
        r#";;; -*- lexical-binding: t; -*-
(setq qa-initial-frame-options
      (list (frame-width) (frame-height)
            (mapcar (lambda (key) (frame-parameter nil key))
                    '(left top name title foreground-color background-color
                      cursor-color internal-border-width font-parameter))
            (face-attribute 'default :foreground nil)
            (face-attribute 'default :background nil)
            (face-attribute 'default :family nil)
            (face-attribute 'default :height nil)))
(defun qa-window-position-matches-p (edges)
  (if (eq qa-command-line-action 'from-top-left)
      (equal (list (car edges) (cadr edges)) '(43 59))
    ;; NSWindow and NSScreen report these rectangles in the same screen coordinates.
    (let ((monitor (cdr (assq 'geometry (frame-monitor-attributes)))))
      (and edges monitor
           (<= (abs (- (nth 2 edges) (+ (nth 0 monitor) (nth 2 monitor) -43))) 1)
           (<= (abs (- (nth 3 edges) (+ (nth 1 monitor) (nth 3 monitor)))) 4)))))
(defun qa-report-window (deadline)
  (let ((edges (frame-edges nil 'outer-edges)))
    (cond
     ((and (qa-window-position-matches-p edges)
           (= (frame-width) 73) (= (frame-height) 29))
      (prin1 (list qa-initial-frame-options qa-command-line-action)
             #'external-debugging-output)
      (kill-emacs 42))
     ((< (float-time) deadline)
      (run-at-time 0.1 nil #'qa-report-window deadline))
     (t
      (prin1 (list 'unexpected-geometry edges (frame-width) (frame-height))
             #'external-debugging-output)
      (kill-emacs 43)))))
(add-hook 'window-setup-hook
          (lambda ()
            (run-at-time 0.2 nil #'qa-report-window (+ (float-time) 12))))
"#,
    )
    .unwrap();
    for (option, geometry, position, action) in [
        ("-g", "73x29+43+59", "43 59", "from-top-left"),
        ("--geometry", "73x29-43-0", "-43 (- 0)", "from-bottom-right"),
    ] {
        let eval = format!("(setq qa-command-line-action '{action})");
        let (_, stderr, status) = remacs(
            &[
                "--no-site-file",
                "--init-directory",
                fixture.0.to_str().unwrap(),
                option,
                geometry,
                "--name",
                "QA frame",
                "--title",
                "QA title",
                "--foreground-color",
                "#123456",
                "--background-color=#fedcba",
                "--cursor-color",
                "#112233",
                "--internal-border",
                "7",
                "--font",
                "Menlo-16",
                "--eval",
                &eval,
            ],
            "",
        );
        assert_eq!(status, 42, "{geometry}: {stderr}");
        let expected = format!(
            "((73 29 ({position} \"QA frame\" \"QA title\" \"#123456\" \"#fedcba\" \
             \"#112233\" 7 \"Menlo-16\") \"#123456\" \"#fedcba\" \"Menlo\" 160) {action})"
        );
        assert!(stderr.contains(&expected), "{geometry}: {stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "places AppKit windows on available displays; run under tools/guarded_exec.py"]
fn macos_window_monitor_records_report_native_membership() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (setq qa-original-frame (selected-frame))
        (let* ((monitors (display-monitor-attributes-list))
               (target (or (cadr monitors) (car monitors)))
               (area (cdr (assq 'workarea target))))
          (setq qa-target-geometry (assq 'geometry target)
                qa-monitor-frame
                (make-frame (list '(name . "QA Monitor") '(width . 70) '(height . 25)
                                  (cons 'left (+ 30 (nth 0 area)))
                                  (cons 'top (+ 30 (nth 1 area)))))))
        (run-at-time 0.2 nil #'qa-check-monitor (+ (float-time) 15))))"#;
    let report = r#"(defun qa-check-monitor (deadline)
      (let* ((terminal (frame-terminal qa-original-frame))
             (monitors (display-monitor-attributes-list terminal))
             (original (frame-monitor-attributes qa-original-frame))
             (selected (frame-monitor-attributes qa-monitor-frame))
             (checks
              (list (and monitors (not (memq nil (mapcar
                        (lambda (monitor)
                          (let ((name (cdr (assq 'name monitor))))
                            (and (stringp name) (> (length name) 0)
                                 (equal (cdr (assq 'source monitor)) "NS")
                                 (not (memq nil (mapcar #'framep (cdr (assq 'frames monitor))))))))
                        monitors))))
                    (eq (car (memq qa-original-frame (cdr (assq 'frames original))))
                        qa-original-frame)
                    (equal (assq 'geometry selected) qa-target-geometry)
                    (eq (car (memq qa-monitor-frame (cdr (assq 'frames selected))))
                        qa-monitor-frame)
                    (equal monitors (ns-display-monitor-attributes-list terminal)))))
        (cond
         ((not (memq nil checks))
          (prin1 (list (window-system) checks) #'external-debugging-output)
          (kill-emacs 42))
         ((< (float-time) deadline)
          (run-at-time 0.1 nil #'qa-check-monitor deadline))
         (t
          (prin1 (list 'monitor-checks checks) #'external-debugging-output)
          (kill-emacs 43)))))"#;
    let (_, stderr, status) = remacs(
        &[
            "-Q", "--init-directory", fixture.0.to_str().unwrap(),
            "--eval", report, "--eval", expression,
        ],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(ns (t t t t t))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "queries displays in a native AppKit window; run under tools/guarded_exec.py"]
fn macos_window_resolves_registered_display_names_and_terminals() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((terminal (frame-terminal))
               (display (terminal-name terminal))
               (queries '(display-color-p xw-display-color-p display-graphic-p display-pixel-width
                          display-pixel-height display-color-cells display-mm-height
                          display-mm-width display-planes x-display-screens
                          x-display-pixel-width x-display-pixel-height
                          x-display-mm-width x-display-mm-height
                          x-server-vendor x-server-version x-server-max-request-size))
               (checks
                (list
                 (equal (x-display-list) (list display))
                 (eq (terminal-live-p terminal) 'ns)
                 (equal display (frame-parameter nil 'display))
                 (not (memq nil
                            (mapcar (lambda (query)
                                      (let ((value (funcall query)))
                                        (and (equal value (funcall query display))
                                             (equal value (funcall query terminal)))))
                                    queries)))
                 (and (> (display-pixel-width display) 0)
                      (> (display-pixel-height display) 0)
                      (integerp (display-mm-width display))
                      (integerp (display-mm-height display)))
                 (= (display-color-cells display)
                    (ash 1 (min 24 (display-planes display))))
                 (equal (x-server-vendor display) "Apple")
                 (equal (display-monitor-attributes-list terminal)
                        (ns-display-monitor-attributes-list terminal))
                 (condition-case e (display-monitor-attributes-list display)
                   (wrong-type-argument (eq (cadr e) 'terminal-live-p)))
                 (condition-case e (display-color-p "qa-unknown-display")
                   (error (eq (car e) 'error))))))
          (prin1 (list (window-system) checks) #'external-debugging-output)
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(ns (t t t t t t t t t t))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under a descendant-aware guard"]
fn macos_window_closes_the_display_through_the_lisp_command_loop() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (setq ns-confirm-quit t)
      (defun qa-close-report (value)
        (prin1 value #'external-debugging-output)
        (terpri #'external-debugging-output))
      (add-hook 'kill-emacs-hook (lambda () (qa-close-report 'kill-hook)))
      (global-set-key [ns-power-off]
        (lambda () (interactive)
          (qa-close-report (list 'event last-input-event))
          (save-buffers-kill-emacs)))
      (add-hook 'window-setup-hook
        (lambda ()
          (let ((display (terminal-name (frame-terminal))))
            (qa-close-report (list 'returned (x-close-connection display)))))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stderr.contains("(returned nil)\n(event ns-power-off)\nkill-hook\n"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "measures Core Text glyphs in a native window; run under tools/guarded_exec.py"]
fn macos_window_reads_coretext_glyph_metrics_and_ranges() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((font (open-font (find-font (font-spec :family "Menlo")) 14))
               (other (open-font (find-font (font-spec :family "Helvetica")) 14))
               (text "A界 i")
               (checks
                (list
                 (equal (font-get-glyphs font 0 4 text)
                        [[0 0 65 36 8 -1 9 11 0 nil] nil
                         [2 2 32 3 8 0 0 0 0 nil] [3 3 105 76 8 1 9 11 0 nil]])
                 (equal (font-get-glyphs font 0 3 [?A ?é ?界])
                        [[0 0 65 36 8 -1 9 11 0 nil] [1 1 233 171 8 0 9 12 1 nil] nil])
                 (equal (font-get-glyphs other 0 5 "W iý")
                        [[0 0 87 58 13 -1 14 11 0 nil] [1 1 32 3 4 0 1 0 0 nil]
                         [2 2 105 76 3 0 3 11 0 nil] [3 3 121 92 7 -1 8 8 4 nil]
                         [4 4 769 366 0 -6 -2 11 -8 nil]])
                 (equal (font-get-glyphs font nil nil (unibyte-string 233 255))
                        [[0 0 233 171 8 0 9 12 1 nil] [1 1 255 193 8 0 9 11 3 nil]])
                 (equal (with-temp-buffer
                          (insert text)
                          (font-get-glyphs font (copy-marker 5) (copy-marker 3)))
                        [[0 0 32 3 8 0 0 0 0 nil] [1 1 105 76 8 1 9 11 0 nil]])
                 (equal (font-get-glyphs font -3 -1 text)
                        [nil [1 1 32 3 8 0 0 0 0 nil]])
                 (equal (condition-case e (font-get-glyphs font 4 1 text) (error e))
                        '(args-out-of-range "A界 i" 4 1))
                 (equal (condition-case e (font-get-glyphs font 0 2 [65 bad]) (error e))
                        '(wrong-type-argument characterp bad))
                 (null (font-get-glyphs font 0 0 "A")))))
          (prin1 (list (window-system) checks) #'external-debugging-output)
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(ns (t t t t t t t t t))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "shapes text with Core Text in a native window; run under a descendant-aware guard"]
fn macos_window_shapes_glyph_strings_with_coretext() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((helvetica (open-font (find-font (font-spec :family "Helvetica")) 14))
               (menlo (open-font (find-font (font-spec :family "Menlo")) 14))
               (hiragino (open-font (find-font (font-spec :family "Hiragino Mincho ProN")) 14))
               (geeza (open-font (find-font (font-spec :family "Geeza Pro")) 14))
               (work (composition-get-gstring nil nil helvetica "office"))
               (unshaped (and (= (length work) 10)
                              (eq (aref (aref work 0) 0) helvetica)
                              (null (aref work 1))
                              (equal (aref work 4) [2 2 102 73 4 -1 5 11 0 nil])))
               (office (font-shape-gstring work 'L2R))
               (cache (and (integerp (aref office 1))
                           (eq office (font-shape-gstring office nil))
                           (eq office (composition-get-gstring 1 -1 helvetica "_office_"))))
               (accent (font-shape-gstring (composition-get-gstring 0 2 menlo "é") nil))
               (missing (font-shape-gstring (composition-get-gstring 0 2 menlo "A界") 'L2R))
               (variant (font-shape-gstring (composition-get-gstring 0 2 hiragino "葛󠄀") 'L2R))
               (rtl (font-shape-gstring (composition-get-gstring 0 3 geeza "لَا") 'R2L))
               (from-buffer (with-temp-buffer
                              (insert "_office_")
                              (narrow-to-region 2 8)
                              (eq office (composition-get-gstring (copy-marker 8) 2 helvetica nil))))
               (fallback (composition-get-gstring 0 2 nil "a界"))
               (checks
                (list
                 unshaped
                 (and (= (length office) 7)
                      (equal (aref office 4) [2 3 0 192 7 -1 7 11 0 nil]))
                 cache
                 (equal (aref accent 2) [0 1 0 171 8 0 9 12 1 nil])
                 (null missing)
                 (equal (aref variant 2) [0 1 0 1481 14 0 14 12 2 nil])
                 (equal (substring rtl 2)
                        [[0 2 1614 882 0 0 4 12 -9 [0 -1 0]] [0 2 0 218 7 0 8 10 0 nil]])
                 from-buffer
                 (and (equal (aref fallback 0) [utf-8-unix 97 30028])
                      (equal (aref fallback 3) [1 1 30028 30028 2 0 2 1 0 nil])
                      (condition-case e (font-shape-gstring fallback nil)
                        (wrong-type-argument (eq (cadr e) 'font-object))))
                 (let ((header (aref (composition-get-gstring 0 2 nil "ab") 0)))
                   (set-terminal-coding-system 'raw-text)
                   (and (eq header (aref (composition-get-gstring 0 2 nil "cd") 0))
                        (equal header [us-ascii 99 100])
                        (progn
                          (set-safe-terminal-coding-system-internal 'iso-latin-1)
                          (equal (aref (composition-get-gstring 0 2 nil "ab") 0)
                                 [iso-latin-1 97 98]))))
                 (progn
                   (garbage-collect)
                   (and (eq office (composition-get-gstring 0 6 helvetica "office"))
                        (progn (clear-composition-cache)
                               (null (aref (composition-get-gstring 0 6 helvetica "office") 1))))))))
          (prin1 (list (window-system) checks) #'external-debugging-output)
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(ns (t t t t t t t t t t t))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit fonts in a native window; run under a descendant-aware guard"]
fn macos_window_reads_native_font_variation_glyphs() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((hiragino (open-font (find-font (font-spec :family "Hiragino Mincho ProN")) 14))
               (menlo (open-font (find-font (font-spec :family "Menlo")) 14))
               (helvetica (open-font (find-font (font-spec :family "Helvetica")) 14))
               (variations (font-variation-glyphs hiragino ?葛))
               (base (aref (aref (font-get-glyphs hiragino 0 1 "葛") 0) 3))
               (replacement (aref (aref (font-get-glyphs menlo 0 1 "�") 0) 3))
               (checks
                (list (equal variations (list (cons #xE0101 base) '(#xE0100 . 1481)))
                      (equal (mapcar #'car (font-variation-glyphs hiragino ?邊))
                             '(#xE0107 #xE0106 #xE0105 #xE0104 #xE0103 #xE0102 #xE0101 #xE0100))
                      (equal (font-variation-glyphs menlo ?日) (list (cons #xE0100 replacement)))
                      (null (font-variation-glyphs helvetica ?A))
                      (equal (condition-case e (font-variation-glyphs menlo -1) (error e))
                             '(wrong-type-argument characterp -1))
                      (equal (condition-case e (font-variation-glyphs nil -1) (error e))
                             '(wrong-type-argument font-object nil)))))
          (prin1 (list (window-system) checks) #'external-debugging-output)
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(stderr.contains("(ns (t t t t t t))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens AppKit fonts in a native window; run under tools/guarded_exec.py"]
fn macos_window_opens_fonts_and_reports_native_metrics() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((spec (font-spec :family "Menlo" :weight 'bold :size 14))
               (entity (find-font spec))
               (font (open-font entity 14))
               (info (font-info font))
               (plain (font-info "Menlo-14"))
               (other (font-info "Helvetica-14"))
               (checks
                (list (and (fontp font 'font-object) (eq (font-get font :type) 'mac-ct)
                           (eq (font-get font :family) 'Menlo)
                           (eq (font-get font :weight) 'bold)
                           (equal (font-get font :size) 14))
                      (equal (query-font font)
                             ["-*-Menlo-bold-normal-normal-*-14-*-*-*-m-0-iso10646-1"
                              nil 14 8 13 3 8 8 nil])
                      (and (font-has-char-p font ?A) (not (font-has-char-p font ?界)))
                      (equal (nthcdr 2 (butlast (append plain nil) 2))
                             '(14 16 0 0 0 8 13 3 8 8))
                      (equal (nthcdr 2 (butlast (append other nil) 2))
                             '(14 16 0 0 0 4 13 3 4 7))
                      (= (aref (font-info spec) 2) 12)
                      (progn (aset info 2 99) (= (aref (font-info font) 2) 14))
                      (equal (list (font-get (open-font entity) :size)
                                   (font-get (open-font entity 0) :size))
                             '(0 120)))))
          (let ((forms (list font
                             (font-spec :family "Menlo" :slant 'italic :size 17)
                             entity)))
            (prin1 (list (window-system) checks
                         (mapcar (lambda (font)
                                   (set-frame-font font)
                                   (mapcar (lambda (key) (face-attribute 'default key nil))
                                           '(:family :height :weight :slant)))
                                 forms))
                   #'external-debugging-output))
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(
        stderr.contains(concat!(
            "(ns (t t t t t t t t) ((\"Menlo\" 140 bold normal) ",
            "(\"Menlo\" 170 regular italic) (\"Menlo\" 170 bold normal)))"
        )),
        "{stderr}"
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "queries AppKit fonts in a native window; run under tools/guarded_exec.py"]
fn macos_window_lists_and_applies_native_font_styles() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let* ((pattern "-*-Menlo-*-*-*-*-*-*-*-*-*-*-*-*")
               (spec (font-spec :family "Menlo" :weight 'bold :size 14))
               (bold (find-font spec))
               (fonts (list-fonts (font-spec :family "Menlo") nil 4))
               (info (font-info "Menlo-14"))
               (default-info (font-info "Menlo"))
               (selected (car (x-list-fonts
                              "-*-Menlo-bold-italic-*-*-16-*-*-*-*-*-*-*"
                              nil nil 1)))
               (checks
                (list
                 (equal (x-list-fonts pattern nil nil 4)
                        '("-*-Menlo-regular-normal-normal-*-*-*-*-*-m-0-iso10646-1"
                          "-*-Menlo-regular-italic-normal-*-*-*-*-*-m-0-iso10646-1"
                          "-*-Menlo-bold-normal-normal-*-*-*-*-*-m-0-iso10646-1"
                          "-*-Menlo-bold-italic-normal-*-*-*-*-*-m-0-iso10646-1"))
                 (= (length (x-family-fonts "Menlo")) 4)
                 (equal (mapcar (lambda (font)
                                  (list (font-get font :weight) (font-get font :slant)))
                                fonts)
                        '((regular normal) (regular italic) (bold normal) (bold italic)))
                 (and (font-match-p spec bold) (eq (font-get bold :family) 'Menlo)
                      (= (font-get bold :size) 0) (= (font-get bold :spacing) 100))
                 (equal (list (aref info 0) (aref info 2) (aref default-info 2))
                        '("-*-Menlo-regular-normal-normal-*-14-*-*-*-m-0-iso10646-1"
                          14 12))
                 (equal (condition-case e (x-list-fonts "Menlo*") (error e))
                        '(error "Invalid font name" "Menlo*"))
                 (null (x-list-fonts "Menlo" nil nil 0)))))
          (set-frame-font selected)
          (prin1 (list (window-system) checks
                       (mapcar (lambda (key) (face-attribute 'default key nil))
                               '(:family :height :weight :slant)))
                 #'external-debugging-output)
          (kill-emacs 42))))"#;
    let (_, stderr, status) = remacs(
        &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(
        stderr.contains("(ns (t t t t t t t) (\"Menlo\" 160 bold italic))"),
        "{stderr}"
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "measures decorated AppKit frames; run under a descendant-aware guard"]
fn macos_frames_preserve_requested_text_dimensions() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(progn
      (defun qa-frame-dimensions (frame)
        (let ((root (frame-root-window frame)))
          (list (frame-width frame) (frame-height frame)
                (frame-total-cols frame) (frame-total-lines frame)
                (frame-text-cols frame) (frame-text-lines frame)
                (frame-char-width frame) (frame-char-height frame)
                (frame-pixel-width frame) (frame-pixel-height frame)
                (frame-text-width frame) (frame-text-height frame)
                (window-total-width root) (window-total-height root)
                (window-body-width root t) (window-body-height root t)
                (frame-scroll-bar-width frame) (frame-scroll-bar-height frame))))
      (defun qa-dimensions-ready-p (frame)
        (let ((title-bar (cdr (assq 'title-bar-size (frame-geometry frame)))))
          (and (consp title-bar) (> (cdr title-bar) 0)
               (= (frame-width frame) (frame-text-cols frame))
               (= (frame-height frame) (frame-text-lines frame)))))
      (defun qa-dimensions-report (deadline)
        (cond
         ((and (qa-dimensions-ready-p qa-raw) (qa-dimensions-ready-p qa-public))
          (prin1 (list (window-system) qa-raw-dimensions
                       (qa-frame-dimensions qa-raw) (qa-frame-dimensions qa-public))
                 #'external-debugging-output)
          (kill-emacs 42))
         ((< (float-time) deadline)
          (run-at-time 0.1 nil #'qa-dimensions-report deadline))
         (t (kill-emacs 43))))
      (add-hook 'window-setup-hook
        (lambda ()
          (setq qa-raw (x-create-frame '((name . "QA raw dimensions")
                                          (width . 72) (height . 27)))
                qa-raw-dimensions (qa-frame-dimensions qa-raw)
                qa-public (make-frame '((name . "QA public dimensions")
                                         (width . (text-pixels . 504))
                                         (height . (text-pixels . 300))
                                         (horizontal-scroll-bars . t))))
          (run-at-time 0.2 nil #'qa-dimensions-report (+ (float-time) 16)))))"#;
    let (_, stderr, status) = remacs_before_deadline(&[
        "-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", expression,
    ]);
    assert_eq!(status, 42, "{stderr}");
    assert!(
        stderr.contains(concat!(
            "(ns (77 27 77 27 72 27 7 14 539 382 504 378 76 26 504 350 15 0) ",
            "(72 27 77 27 72 27 7 14 539 382 504 378 76 26 504 350 15 0) ",
            "(72 21 77 22 72 21 7 14 539 319 504 300 76 21 504 272 15 15))",
        )),
        "{stderr}"
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens native AppKit windows; run under tools/guarded_exec.py"]
fn macos_x_create_frame_uses_open_display_and_raw_defaults() {
    let fixture = FileArgumentFixture::new();
    let expression = r##"(add-hook 'window-setup-hook
      (lambda ()
        (setq qa-frame-hooks nil)
        (add-hook 'before-make-frame-hook (lambda () (push 'before qa-frame-hooks)))
        (add-hook 'after-make-frame-functions (lambda (_) (push 'after qa-frame-hooks)))
        (setq default-frame-alist '((height . 27) (internal-border-width . 2)))
        (setq window-system-default-frame-alist '((ns (internal-border-width . 7))))
        (let ((display (terminal-name (frame-terminal))))
          (setq qa-display-before (x-display-list)
                qa-display-open (x-open-connection "ns")
                qa-raw-frame
                (x-create-frame `((name . "QA raw")
                                  (terminal . ,display)
                                  (width . 72)
                                  (background-color . "#111111")
                                  (left-fringe . 0) (right-fringe . 0)
                                  (vertical-scroll-bars . nil)))
                qa-display-matches (equal (x-display-list) (list display))))
        (run-at-time 0.2 nil #'qa-report-frame (+ (float-time) 15))))"##;
    let report = r#"(defun qa-report-frame (deadline)
      (cond
       ((frame-parameter qa-raw-frame 'remacs--frame-geometry)
        (let ((height (face-attribute 'default :height qa-raw-frame)))
          (prin1 (list (length qa-display-before) qa-display-open qa-display-matches
                       (xw-color-values "black") (window-system qa-raw-frame)
                       (terminal-live-p (frame-terminal qa-raw-frame))
                       (mapcar (lambda (key) (frame-parameter qa-raw-frame key))
                               '(name width height internal-border-width foreground-color
                                 background-color cursor-color background-mode))
                       (face-attribute 'default :foreground qa-raw-frame)
                       (face-attribute 'default :background qa-raw-frame)
                       (and (integerp height) (> height 1))
                       qa-frame-hooks)
                 #'external-debugging-output))
        (delete-frame qa-raw-frame)
        (kill-emacs 42))
       ((< (float-time) deadline)
        (run-at-time 0.1 nil #'qa-report-frame deadline))
       (t (kill-emacs 43))))"#;
    let (_, stderr, status) = remacs(
        &[
            "-Q", "--init-directory", fixture.0.to_str().unwrap(),
            "--eval", report, "--eval", expression,
        ],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(
        stderr.contains(concat!(
            "(1 nil t (0 0 0) ns ns (\"QA raw\" 72 27 2 \"Black\" \"#111111\" nil nil) ",
            "\"Black\" \"#111111\" t nil)"
        )),
        "{stderr}"
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens two native AppKit windows; run under tools/guarded_exec.py"]
fn macos_make_frame_applies_defaults_and_creation_hooks() {
    let fixture = FileArgumentFixture::new();
    let expression = r##"(add-hook 'window-setup-hook
      (lambda ()
        (setq qa-frame-hooks nil)
        (add-hook 'before-make-frame-hook
                  (lambda () (push 'before qa-frame-hooks)))
        (add-hook 'after-make-frame-functions
                  (lambda (frame) (push (frame-parameter frame 'name) qa-frame-hooks)))
        (setq default-frame-alist
              '((width . 74) (height . 26) (internal-border-width . 5)
                (foreground-color . "#123456") (background-color . "#fedcba")
                (qa-inherited . global)))
        (setq window-system-default-frame-alist
              '((ns (width . 75) (internal-border-width . 7) (font . "Menlo-16"))))
        (setq frame-inherited-parameters '(qa-inherited))
        (set-frame-parameter nil 'qa-inherited 'original)
        (setq qa-origin-frame (selected-frame)
              qa-new-frame (make-frame '((name . "QA New") (height . 27))))
        (run-at-time 0.2 nil #'qa-report-frame (+ (float-time) 15))))"##;
    let report = r#"(defun qa-report-frame (deadline)
      (cond
       ((frame-parameter qa-new-frame 'remacs--frame-geometry)
        (prin1 (list (window-system qa-new-frame)
                     (terminal-live-p (frame-terminal qa-new-frame))
                     (eq (frame-terminal qa-origin-frame) (frame-terminal qa-new-frame))
                     qa-frame-hooks
                     (mapcar (lambda (key) (frame-parameter qa-new-frame key))
                             '(name width height internal-border-width foreground-color
                               background-color cursor-color font-parameter tool-bar-lines
                               vertical-scroll-bars qa-inherited))
                     (mapcar (lambda (key) (face-attribute 'default key qa-new-frame))
                             '(:foreground :background :family :height)))
               #'external-debugging-output)
        (delete-frame qa-new-frame)
        (kill-emacs 42))
       ((< (float-time) deadline)
        (run-at-time 0.1 nil #'qa-report-frame deadline))
       (t (kill-emacs 43))))"#;
    let (_, stderr, status) = remacs(
        &[
            "-Q", "--init-directory", fixture.0.to_str().unwrap(),
            "--eval", report, "--eval", expression,
        ],
        "",
    );
    assert_eq!(status, 42, "{stderr}");
    assert!(
        stderr.contains(concat!(
            "(ns ns t (\"QA New\" before) (\"QA New\" 75 27 7 \"#123456\" \"#fedcba\" ",
            "\"black\" \"Menlo-16\" 1 right original) (\"#123456\" \"#fedcba\" \"Menlo\" 160))"
        )),
        "{stderr}"
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens native AppKit windows; run under tools/guarded_exec.py"]
fn macos_window_uses_native_default_font_and_startup_colors() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (let ((font (frame-parameter nil 'font))
              (family (face-attribute 'default :family nil))
              (height (face-attribute 'default :height nil))
              (native (font-at 0 nil "L")))
          (prin1 (list (window-system)
                       (mapcar (lambda (key) (frame-parameter nil key))
                               '(foreground-color background-color cursor-color background-mode))
                       (list (face-attribute 'default :foreground nil)
                             (face-attribute 'default :background nil)
                             (face-attribute 'cursor :background nil))
                       (and (stringp font) (not (equal font "tty"))
                            (equal font (cdr (assq 'font (frame-parameters))))
                            (stringp family) (not (equal family "default"))
                            (integerp height) (> height 1)
                            (fontp native 'font-object)
                            (eq (font-get native :family) (intern family))
                            (= height (* 10 (aref (font-info native) 2)))))
                 #'external-debugging-output))
        (kill-emacs 42)))"#;
    for (options, expected) in [
        (
            &[][..],
            r#"(ns ("Black" "White" "black" light) ("Black" "White" "black") t)"#,
        ),
        (
            &["--font", "Menlo-16"],
            r#"(ns ("Black" "White" "black" light) ("Black" "White" "black") t)"#,
        ),
        (
            &["--reverse-video"],
            r#"(ns ("White" "Black" "white" dark) ("White" "Black" "white") t)"#,
        ),
        (
            &["--reverse-video", "--foreground-color", "#123456"],
            r##"(ns ("#123456" "#123456" "white" dark) ("#123456" "#123456" "white") t)"##,
        ),
        (
            &["--reverse-video", "--background-color=#fedcba", "--cursor-color", "#112233"],
            r##"(ns ("#fedcba" "#fedcba" "#112233" light) ("#fedcba" "#fedcba" "#112233") t)"##,
        ),
    ] {
        let mut args = vec!["-Q", "--init-directory", fixture.0.to_str().unwrap()];
        args.extend_from_slice(options);
        args.extend(["--eval", expression]);
        let (_, stderr, status) = remacs(&args, "");
        assert_eq!(status, 42, "{options:?}: {stderr}");
        assert!(stderr.contains(expected), "{options:?}: {stderr}");
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit window; run under a descendant-aware guard"]
fn macos_basic_display_omits_optional_decorations() {
    let fixture = FileArgumentFixture::new();
    let expression = r#"(add-hook 'window-setup-hook
      (lambda ()
        (prin1 (list (window-system) emacs-basic-display no-blinking-cursor blink-cursor-mode
                     menu-bar-mode tab-bar-mode tool-bar-mode global-font-lock-mode
                     (assq 'vertical-scroll-bars initial-frame-alist)
                     (mapcar (lambda (p) (frame-parameter nil p))
                             '(menu-bar-lines tool-bar-lines tab-bar-lines vertical-scroll-bars)))
               #'external-debugging-output)
        (kill-emacs 41)))"#;
    let (_, stderr, status) = remacs(
        &[
            "-Q", "--basic-display", "--init-directory", fixture.0.to_str().unwrap(),
            "--eval", expression,
        ],
        "",
    );
    assert_eq!(status, 41, "{stderr}");
    assert!(stderr.contains("(ns t t nil nil nil nil nil (vertical-scroll-bars) (0 0 0 nil))"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens an AppKit window and spawns a compiler; run under the repository guard"]
fn macos_window_jit_compiles_loaded_bytecode() {
    let fixture = FileArgumentFixture::new();
    let directory = fixture.0.to_str().unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/native_jit.el");
    let (_, stderr, status) = remacs(
        &["-Q", "--chdir", directory, "--init-directory", directory, "-l", script.to_str().unwrap()],
        "",
    );
    assert_eq!(status, 0, "{stderr}");
    assert!(stderr.contains("(:before t 42 99 1)"), "{stderr}");
    assert!(stderr.contains(
        "(:after t 42 nil 99 1 (\"qa-jit-on.el\") t (t t t t t t))"
    ), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native AppKit WebKit view; run under tools/guarded_exec.py"]
fn macos_window_hosts_webkit_xwidget_and_dispatches_javascript() {
    let fixture = FileArgumentFixture::new();
    std::fs::write(
        fixture.0.join("日本語 page.html"),
        "<!doctype html><meta charset=utf-8><title>WebKit 確認</title><p id=hello>日本語を表示</p>",
    )
    .unwrap();
    let script = fixture.0.join("webkit-test.el");
    std::fs::write(
        &script,
        r#";;; -*- lexical-binding: t; -*-
           (defun remacs-test-xwidget-result (widget view result)
             (let* ((table (make-hash-table :test 'equal))
                    (buffer (xwidget-buffer widget))
                    (geometry (xwidget-view-info view))
                    (checks
                     (list (equal (cdr (assoc "text" (append result nil)))
                                  ["日本語を表示" t nil])
                           (eq (type-of widget) 'xwidget)
                           (eq (type-of view) 'xwidget-view)
                           (eq (xwidget-view-model view) widget)
                           (eq (xwidget-view-window view) (get-buffer-window buffer))
                           (not (null (memq view xwidget-view-list)))
                           (not (null (memq widget (get-buffer-xwidgets buffer))))
                           (< 0 (aref geometry 2))
                           (< 0 (aref geometry 3)))))
               (puthash widget 'model table)
               (when (memq nil checks)
                 (error "Unexpected WebKit result %S with checks %S" result checks))
               (kill-xwidget widget)
               (unless (and (xwidgetp widget) (not (xwidget-live-p widget))
                            (null (xwidget-buffer widget))
                            (null (xwidget-view-lookup widget))
                            (eq (gethash widget table) 'model))
                 (error "WebKit model remained attached"))
               (princ "WebKit view and JavaScript verified" #'external-debugging-output)
               (kill-emacs 0)))
           (defun remacs-test-xwidget-ready ()
             (let* ((widget (xwidget-webkit-last-session))
                    (view (and widget (xwidget-view-lookup widget))))
               (if (and view (equal (xwidget-webkit-title widget) "WebKit 確認"))
                   (xwidget-webkit-execute-script
                    widget "({text: [document.querySelector('#hello').textContent, true, null]})"
                    (lambda (result)
                      (condition-case problem
                          (remacs-test-xwidget-result widget view result)
                        (error
                         (princ (format "WebKit callback failed: %S" problem)
                                #'external-debugging-output)
                         (kill-emacs 25)))))
                 (run-at-time 0.15 nil #'remacs-test-xwidget-ready))))
           (require 'url-util)
           (xwidget-webkit-browse-url
            (url-encode-url
             (concat "file://" (expand-file-name "日本語 page.html"
                                                (file-name-directory load-file-name))))
            t)
           (run-at-time 0.15 nil #'remacs-test-xwidget-ready)
           (run-at-time 25 nil
             (lambda ()
               (let ((widget (xwidget-webkit-last-session)))
                 (princ (format "WebKit test timed out: %S"
                                (and widget
                                     (list (xwidget-webkit-title widget)
                                           (xwidget-webkit-uri widget)
                                           (xwidget-view-lookup widget))))
                        #'external-debugging-output))
               (kill-emacs 24)))
"#,
    )
    .unwrap();
    let (_, stderr, code) = remacs(
        &[
            "-Q",
            "--init-directory",
            fixture.0.to_str().unwrap(),
            "-l",
            script.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.contains("WebKit view and JavaScript verified"), "{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens a native WebKit view and loopback server; run under tools/guarded_exec.py"]
fn macos_window_exercises_webkit_search_keys_popup_and_download() {
    let runner = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/xwidget_browser_actions.py");
    let output = Command::new("python3")
        .arg(runner)
        .arg(env!("CARGO_BIN_EXE_remacs"))
        .output()
        .expect("start WebKit browser fixture");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains("WEBKIT ACTIONS OK"), "{stdout}\n{stderr}");
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens native AppKit windows; run under tools/guarded_exec.py"]
fn macos_window_setup_reports_lisp_errors_and_honors_requested_exit() {
    let fixture = FileArgumentFixture::new();
    for (hook, expected_status, message) in [
        ("(lambda () (kill-emacs 37))", 37, None),
        ("(lambda () (error \"Window setup fixture\"))", 1, Some("Window setup fixture")),
    ] {
        let expression = format!("(add-hook 'window-setup-hook {hook})");
        let (_, stderr, status) = remacs(
            &["-Q", "--init-directory", fixture.0.to_str().unwrap(), "--eval", &expression],
            "",
        );
        assert_eq!(status, expected_status, "{stderr}");
        if let Some(message) = message {
            assert!(stderr.contains(message), "{stderr}");
        } else {
            assert!(!stderr.contains("gui error"), "{stderr}");
        }
    }

    std::fs::write(
        fixture.0.join("early-init.el"),
        r#";;; -*- lexical-binding: t; -*-
(setq debugger
      (lambda (&rest arguments)
        (write-region
         (prin1-to-string (list (car arguments) (cadr arguments)
                               (plist-get (cddr arguments) :backtrace-base)))
         nil (expand-file-name "debug-result" user-emacs-directory) nil 'silent)
        (kill-emacs 37)))
"#,
    ).unwrap();
    std::fs::write(
        fixture.0.join("init.el"),
        ";;; -*- lexical-binding: t; -*-\n(error \"Init debugger fixture\")\n",
    ).unwrap();
    let (_, stderr, status) = remacs(
        &[
            "--debug-init", "--init-directory", fixture.0.to_str().unwrap(),
            "--eval", "(kill-emacs 99)",
        ],
        "",
    );
    assert_eq!(status, 37, "{stderr}");
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("debug-result")).unwrap(),
        "(error (error \"Init debugger fixture\") startup--debug)"
    );
}

#[test]
fn build_identity_is_reproducible_and_records_the_configured_target() {
    let expression = "(let ((print-escape-newlines t)) \
        (prin1 (list system-configuration emacs-build-system emacs-build-time (emacs-version))))";
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_remacs"))
            .args(["-Q", "--batch", "--eval", expression])
            // The configured target belongs to the binary, not its caller.
            .env("REMACS_SYSTEM_CONFIGURATION", "runtime-value")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let first = run();
    assert!(
        first.starts_with(&format!(
            "(\"{}\" nil nil \"GNU Emacs 31.1 (build ",
            env!("REMACS_SYSTEM_CONFIGURATION")
        )),
        "{first}"
    );
    assert!(!first.contains("\\n of "), "{first}");
    assert_eq!(first, run(), "build identity changed between processes");
    if let Some(gnu) = std::env::var_os("GNU_EMACS") {
        let output = Command::new(gnu)
            .args(["-Q", "--batch", "--eval", expression])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(first, String::from_utf8_lossy(&output.stdout));
    }
}

#[test]
fn eval_runs_lisp() {
    let (o, _e, code) = remacs(&["--batch", "--eval", "(princ (+ 1 2))"], "");
    assert_eq!(o, "3");
    assert_eq!(code, 0);
}

// Issue #225: the reference GNU 31.1 reads only the first object from
// each argument. Later forms and even invalid trailing syntax are unread.
#[test]
fn eval_first_object_leaves_trailing_input_unread() {
    for option in ["--eval", "--execute"] {
        for (expression, expected) in [
            ("(princ 1) (princ 2)", "1"),
            ("(princ 1))", "1"),
            ("; leading comment\n(princ 1) (error \"unread\")", "1"),
            ("(princ 1) ; trailing comment", "1"),
            ("nil (princ 2)", ""),
            ("123", ""),
        ] {
            let args = ["-Q", "--batch", option, expression];
            if let Some(gnu) = std::env::var_os("GNU_EMACS") {
                let result = Command::new(gnu).args(args).output().unwrap();
                assert_eq!(result.status.code(), Some(0), "{expression}");
                assert_eq!(String::from_utf8_lossy(&result.stdout), expected);
            }
            let (output, errors, status) = remacs(&args, "");
            assert_eq!(status, 0, "{option} {expression}: {errors}");
            assert_eq!(output, expected, "{option} {expression}");
        }
    }
}

#[test]
fn eval_first_read_error_aborts_remaining_options() {
    for option in ["--eval", "--execute"] {
        for (expression, condition) in [
            ("", "end-of-file"),
            (" \t\n", "end-of-file"),
            ("; only a comment", "end-of-file"),
            ("(princ 1", "end-of-file"),
            (") (princ 2)", "invalid-read-syntax"),
        ] {
            // A read failure must exit 255 before a later action can exit 17.
            let args = [
                "-Q",
                "--batch",
                option,
                expression,
                "--eval",
                "(kill-emacs 17)",
            ];
            if let Some(gnu) = std::env::var_os("GNU_EMACS") {
                let result = Command::new(gnu).args(args).output().unwrap();
                assert_eq!(result.status.code(), Some(255), "{expression}");
                let diagnostic = format!(
                    "{}{}",
                    String::from_utf8_lossy(&result.stdout),
                    String::from_utf8_lossy(&result.stderr)
                );
                assert!(diagnostic.contains(condition), "{diagnostic}");
            }
            let (_output, errors, status) = remacs(&args, "");
            assert_eq!(status, 255, "{option} {expression}: {errors}");
            assert!(errors.contains(condition), "{errors}");
        }
    }
}

#[test]
fn eval_first_form_keeps_lexical_evaluation_and_option_order() {
    for (first, second) in [("--eval", "--execute"), ("--execute", "--eval")] {
        let args = [
            "-Q",
            "--batch",
            first,
            "(setq qa225-value 41) (setq qa225-value 0)",
            second,
            "(prin1 (list lexical-binding (let ((x qa225-value)) (funcall (lambda () (+ x 1))))))",
        ];
        if let Some(gnu) = std::env::var_os("GNU_EMACS") {
            let result = Command::new(gnu).args(args).output().unwrap();
            assert_eq!(result.status.code(), Some(0));
            assert_eq!(String::from_utf8_lossy(&result.stdout), "(t 42)");
        }
        let (output, errors, status) = remacs(&args, "");
        assert_eq!(status, 0, "{errors}");
        assert_eq!(output, "(t 42)");
    }
}

#[test]
fn a_worker_can_exit_the_batch_process() {
    let (out, _, code) = remacs(
        &[
            "-Q",
            "--batch",
            "--eval",
            "(progn (make-thread (lambda () (thread-yield) (kill-emacs 23))) \
           (thread-yield) (thread-yield) (princ \"unreachable\"))",
        ],
        "",
    );
    assert_eq!(code, 23);
    assert_eq!(out, "");
}

#[test]
fn quick_start_symbol_metadata_matches_gnu() {
    // Probe before loading Lisp source: those loads may legitimately
    // require cl-macs, pcase, gv and icons and change their metadata.
    let expression = "(prin1 (list (length (face-list)) \
        (mapcar #'fboundp '(cl-declaim cl-proclaim cl-loop cl-case)) \
        (get 'pcase 'lisp-indent-function) (get 'pcase 'edebug-form-spec) \
        (symbol-plist 'car) (featurep 'cl-macs) (featurep 'gv) \
        (featurep 'icons) (featurep 'cl-lib)))";
    let expected = "(187 (nil nil nil nil) nil nil (slot-name t) nil nil nil nil)";
    if let Some(gnu) = std::env::var_os("GNU_EMACS") {
        let output = Command::new(gnu)
            .args(["-Q", "--batch", "--eval", expression])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
    let (output, errors, status) = remacs(&["-Q", "--batch", "--eval", expression], "");
    assert_eq!(status, 0, "{errors}");
    assert_eq!(output, expected);
}

#[test]
fn boot_dependencies_allow_unloading_cl_lib() {
    let expression = "(progn (require 'cl-lib) \
        (prin1 (list (unload-feature 'cl-lib) (featurep 'cl-lib) (fboundp 'cl-plusp))))";
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("remacs-unload-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    for cwd in [std::path::Path::new(env!("CARGO_MANIFEST_DIR")), &directory] {
        for source in [false, true] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_remacs"));
            command
                .current_dir(cwd)
                .args(["-Q", "--batch", "--eval", expression]);
            if source {
                command.env("REMACS_NO_ELC", "1");
            } else {
                command.env_remove("REMACS_NO_ELC");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "cwd={cwd:?}, source={source}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), "(nil nil nil)");
        }
    }
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn boot_menu_properties_keep_functions_and_runtime_closures_trim_context() {
    let expression = r#"(let ((cua-mode nil) (mark-active nil))
      (prin1 (list
        (mapcar (lambda (name)
          (let* ((item (cdr (assq name (cdr menu-bar-edit-menu))))
                 (keys (plist-get (nthcdr 3 item) :keys))
                 (wanted (cond ((eq name 'cut) "\\[kill-region]")
                               ((eq name 'paste) "\\[yank]")
                               ((featurep 'ns) "\\[ns-copy-including-secondary]")
                               (t "\\[kill-ring-save]"))))
            (list (functionp keys) (and keys (equal (funcall keys) wanted)))))
          '(cut copy paste))
        (let* ((item (cdr (assq 'paste (cdr menu-bar-edit-menu))))
               (enable (plist-get (nthcdr 3 item) :enable)))
          (functionp (cadr (cadr enable))))
        (eval '(let ((unused-menu (make-sparse-keymap "E")))
                 (aref (lambda () "k") 2)) t))))"#;
    let expected = "(((t t) (t t) (t t)) t (t))";
    if let Some(gnu) = std::env::var_os("GNU_EMACS") {
        let output = Command::new(gnu)
            .args(["-Q", "--batch", "--eval", expression])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
    let (output, errors, status) = remacs(&["-Q", "--batch", "--eval", expression], "");
    assert_eq!(status, 0, "{errors}");
    assert_eq!(output, expected);
}

#[test]
fn remote_identification_autoloads_tramp_on_first_call() {
    // No source/framework is loaded before the first file-remote-p call.
    let expression = "(prin1 (list (featurep 'tramp) \
        (file-remote-p \"/ssh:qa21.invalid:/file\") \
        (file-remote-p \"/ssh:u@qa21.invalid#2222:/file\" 'host) \
        (file-remote-p \"/ssh:qa21.invalid:/file\" nil t) (featurep 'tramp)))";
    let expected = "(nil \"/ssh:qa21.invalid:\" \"qa21.invalid#2222\" nil t)";
    if let Some(gnu) = std::env::var_os("GNU_EMACS") {
        let output = Command::new(gnu)
            .args(["-Q", "--batch", "--eval", expression])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
    let (output, errors, status) = remacs(&["-Q", "--batch", "--eval", expression], "");
    assert_eq!(status, 0, "{errors}");
    assert_eq!(output, expected);
}

#[test]
fn synchronous_process_stderr_stays_with_destination() {
    let expression = r#"(let ((print-escape-newlines t))
      (prin1 (list
        (with-temp-buffer
          (call-process "sh" nil t nil "-c" "echo out; echo qa25-child-stderr >&2")
          (buffer-string))
        (with-temp-buffer
          (insert "input")
          (call-process-region 1 6 "sh" t '(t nil) nil "-c"
                               "echo out; echo qa25-child-stderr >&2")
          (buffer-string)))))"#;
    let expected = r#"("out\nqa25-child-stderr\n" "out\n")"#;
    let (output, errors, status) = remacs(&["-Q", "--batch", "--eval", expression], "");
    assert_eq!(status, 0, "{errors}");
    assert_eq!(output, expected);
    assert!(
        !errors.contains("qa25-child-stderr"),
        "child stderr leaked: {errors}"
    );
}

#[test]
fn eval_error_exits_nonzero() {
    let (_o, e, code) = remacs(&["--batch", "--eval", "(car 1)"], "");
    assert_ne!(code, 0);
    assert!(e.contains("Error"), "stderr: {}", e);
}

#[test]
fn eval_uncaught_throw_reports() {
    let (_o, e, code) = remacs(&["--batch", "--eval", "(throw 'x 1)"], "");
    assert_ne!(code, 0);
    assert!(
        e.contains("no-catch") || e.contains("throw"),
        "stderr: {}",
        e
    );
}

#[test]
fn script_loads_file() {
    let dir = std::env::temp_dir().join("remacs-cli-test.el");
    std::fs::write(&dir, "(princ \"from-file\")").unwrap();
    let (o, _e, code) = remacs(&["--script", dir.to_str().unwrap()], "");
    assert_eq!(o, "from-file");
    assert_eq!(code, 0);
    let _ = std::fs::remove_file(&dir);
}

#[test]
fn source_with_elc_suffix_requires_script_evaluation() {
    let file = std::env::temp_dir().join(format!("remacs-cli-header-{}.elc", std::process::id()));
    std::fs::write(&file, "(princ \"source-script\")").unwrap();
    let path = file.to_str().unwrap();
    let (output, error, code) = remacs(&["--batch", "-l", path], "");
    assert_ne!(code, 0);
    assert!(output.is_empty());
    assert!(error.contains("was not compiled in Emacs"), "{error}");
    let (output, error, code) = remacs(&["--script", path], "");
    let _ = std::fs::remove_file(&file);
    assert_eq!(code, 0, "{error}");
    assert_eq!(output, "source-script");
}

#[test]
fn script_missing_file_errors() {
    let (_o, e, code) = remacs(&["--script", "/nonexistent/remacs-nope.el"], "");
    assert_ne!(code, 0);
    let _ = e;
}

#[test]
fn load_flag_evals_file() {
    let dir = std::env::temp_dir().join("remacs-cli-load.el");
    std::fs::write(&dir, "(princ 42)").unwrap();
    let (o, _e, code) = remacs(&["--batch", "-l", dir.to_str().unwrap()], "");
    assert_eq!(o, "42");
    assert_eq!(code, 0);
    let _ = std::fs::remove_file(&dir);
}

#[test]
fn batch_flag_exits_cleanly() {
    let (_o, _e, code) = remacs(&["--batch", "-Q"], "");
    assert_eq!(code, 0);
}

#[test]
fn no_window_flag_is_accepted() {
    let (_o, _e, code) = remacs(&["-nw", "--batch"], "");
    assert_eq!(code, 0);
}

#[test]
fn debug_init_sets_the_startup_flag_in_batch() {
    for option in ["--debug-init", "-debug-init"] {
        let (stdout, stderr, status) = remacs(
            &["-Q", "--batch", option, "--eval", "(prin1 (list init-file-debug user-init-file))"],
            "",
        );
        assert_eq!(status, 0, "{option}: {stderr}");
        assert_eq!(stdout, "(t nil)", "{option}: {stderr}");
    }
}

#[test]
fn basic_display_and_no_blink_are_early_startup_options() {
    let expression = r#"(prin1 (list emacs-basic-display no-blinking-cursor blink-cursor-mode
           menu-bar-mode tab-bar-mode tool-bar-mode global-font-lock-mode
           (assq 'vertical-scroll-bars initial-frame-alist)
           (mapcar (lambda (p) (frame-parameter nil p))
                   '(menu-bar-lines tool-bar-lines tab-bar-lines vertical-scroll-bars))))"#;
    for option in ["-D", "--basic-display", "-basic-display"] {
        let (stdout, stderr, status) = remacs(&["-Q", "--batch", option, "--eval", expression], "");
        assert_eq!(status, 0, "{option}: {stderr}");
        assert_eq!(stdout, "(t t nil nil nil nil nil (vertical-scroll-bars) (1 nil 0 nil))", "{option}");
    }
    for option in ["-nbc", "--no-blinking-cursor", "-no-blinking-cursor"] {
        let (stdout, stderr, status) = remacs(
            &[
                "-Q", "--batch", option, "--eval",
                "(prin1 (list emacs-basic-display no-blinking-cursor blink-cursor-mode initial-frame-alist))",
            ], "",
        );
        assert_eq!(status, 0, "{option}: {stderr}");
        assert_eq!(stdout, "(nil t nil nil)", "{option}");
    }
}

#[test]
fn batch_byte_compiler_emits_a_loadable_lexical_closure() {
    let fixture = FileArgumentFixture::new();
    let source = fixture.0.join("offset.el");
    std::fs::write(
        &source,
        ";;; -*- lexical-binding: t; -*-\n(defun qa-offset (n) (lambda (x) (+ n x)))\n",
    )
    .unwrap();
    let (_, stderr, status) = remacs(
        &["-Q", "--batch", "-f", "batch-byte-compile", source.to_str().unwrap()],
        "",
    );
    assert_eq!(status, 0, "{stderr}");
    let compiled = source.with_extension("elc");
    assert!(compiled.is_file(), "{stderr}");
    let (output, stderr, status) = remacs(
        &[
            "-Q", "--batch", "-l", compiled.to_str().unwrap(), "--eval",
            "(prin1 (list (byte-code-function-p (symbol-function 'qa-offset))
                          (funcall (qa-offset 40) 2)))",
        ],
        "",
    );
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(output, "(t 42)");
}

#[test]
fn batch_loads_legacy_bytecode_with_lazy_constants() {
    let fixture = FileArgumentFixture::new();
    let file = fixture.0.join("legacy.elc");
    let mut bytes =
        b";ELC\x1d\0\0\0\n;;; Compiled\n;;; in Emacs version 29.4\n;;; with all optimizations.\n\n\n\n"
            .to_vec();
    let payload = " (\"\\300\\207\" . [\"日本語\"])\x1f";
    bytes.extend_from_slice(format!("#@{}", payload.len()).as_bytes());
    let offset = bytes.len() + 1;
    bytes.extend_from_slice(payload.as_bytes());
    bytes.extend_from_slice(
        format!("\n(defalias 'qa-legacy-bytecode #[0 (#$ . {offset}) nil 1])\n").as_bytes(),
    );
    std::fs::write(&file, bytes).unwrap();
    let expression = format!(
        r#"(prin1
             (mapcar (lambda (force)
                       (let ((load-force-doc-strings force))
                         (load {file:?} nil t t)
                         (let ((function (symbol-function 'qa-legacy-bytecode)))
                           (list (byte-code-function-p function) (funcall function)
                                 (type-of (aref function 1)) (aref function 2)))))
                     '(nil t)))"#
    );
    let (stdout, stderr, status) = remacs(&["-Q", "--batch", "--eval", &expression], "");
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        stdout,
        "((t \"日本語\" string [\"日本語\"]) (t \"日本語\" string [\"日本語\"]))"
    );
}

#[test]
fn quit_flow_reports() {
    let (_o, e, code) = remacs(&["--batch", "--eval", "(signal 'quit nil)"], "");
    assert_ne!(code, 0);
    let _ = e;
}

#[test]
fn interactive_without_tty_errors() {
    // No tty in test env → run_editor fails cleanly.
    let (_o, e, code) = remacs(&["-nw"], "");
    assert_ne!(code, 0);
    assert!(
        e.contains("terminal") || e.contains("error"),
        "stderr: {}",
        e
    );
}

#[test]
fn file_arg_enters_interactive_path() {
    let dir = std::env::temp_dir().join("remacs-cli-visit.txt");
    std::fs::write(&dir, "hello").unwrap();
    let (_o, _e, code) = remacs(&["-nw", dir.to_str().unwrap()], "");
    assert_ne!(code, 0); // still fails at run_editor without a tty
    let _ = std::fs::remove_file(&dir);
}

// Issue #226: file arguments are actions in the same stream as --eval.
struct FileArgumentFixture(std::path::PathBuf);
impl FileArgumentFixture {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "remacs-cli-files-{}-{nonce}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/first file.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("second.txt"), "beta\n").unwrap();
        Self(dir)
    }

    fn check(&self, args: &[&str], expected: &str) {
        if let Some(gnu) = std::env::var_os("GNU_EMACS") {
            let result = Command::new(gnu)
                .current_dir(&self.0)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                result.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&result.stdout), expected);
        }
        for source in [false, true] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_remacs"));
            command.current_dir(&self.0).args(args);
            if source {
                command.env("REMACS_NO_ELC", "1");
            } else {
                command.env_remove("REMACS_NO_ELC");
            }
            let result = command.output().unwrap();
            assert_eq!(
                result.status.code(),
                Some(0),
                "source={source}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&result.stdout),
                expected,
                "source={source}"
            );
        }
    }
}
impl Drop for FileArgumentFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn batch_exec_path_preserves_empty_entries_and_helper_directories() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = FileArgumentFixture::new();
    let helper = fixture.0.join("qa-startup-path");
    std::fs::write(&helper, "#!/bin/sh\nprintf 'from cwd'\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();

    for path in [Some(":/bin/::relative/:"), Some(""), None] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_remacs"));
        command
            .current_dir(&fixture.0)
            .env("EMACSPATH", "helper-tools:/usr/libexec/")
            .args(["-Q", "--batch", "--eval"]);
        let (expression, expected) = match path {
            Some(":/bin/::relative/:") => (
                r#"(prin1 (list exec-path exec-directory
                         (with-temp-buffer
                           (call-process "qa-startup-path" nil t)
                           (buffer-string))))"#,
                r#"(("." "/bin/" "." "relative/" "." "helper-tools" "/usr/libexec/") "helper-tools/" "from cwd")"#,
            ),
            _ => (
                r#"(prin1 (list (and (member "/usr/bin" exec-path) t)
                               (last exec-path 2) exec-directory))"#,
                r#"(t ("helper-tools" "/usr/libexec/") "helper-tools/")"#,
            ),
        };
        if let Some(path) = path {
            command.env("PATH", path);
        } else {
            command.env_remove("PATH");
        }
        let output = command.arg(expression).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
}

#[test]
fn batch_file_arguments_use_the_startup_directory_in_order() {
    let files = FileArgumentFixture::new();
    files.check(
        &[
            "-Q",
            "--batch",
            "sub/first file.txt",
            "--eval",
            "(princ (buffer-string))",
            "second.txt",
            "--execute",
            "(princ (buffer-string))",
        ],
        "alpha\nbeta\n",
    );
    // Batch is a startup switch even when it follows the first file.
    files.check(
        &[
            "-Q",
            "sub/first file.txt",
            "--batch",
            "--eval",
            "(princ (buffer-string))",
        ],
        "alpha\n",
    );
}

#[test]
fn batch_file_arguments_reselect_existing_buffers_and_keep_point() {
    let files = FileArgumentFixture::new();
    files.check(
        &[
            "-Q",
            "--batch",
            "sub/first file.txt",
            "--eval",
            "(progn (princ (buffer-string)) (goto-char 3))",
            "second.txt",
            "--eval",
            "(princ (buffer-string))",
            "sub/first file.txt",
            "--eval",
            "(prin1 (list (point) (buffer-string)))",
        ],
        "alpha\nbeta\n(3 \"alpha\n\")",
    );
}

#[test]
fn batch_file_arguments_reach_exit_hooks_and_allow_new_files() {
    let files = FileArgumentFixture::new();
    files.check(
        &[
            "-Q",
            "--batch",
            "--eval",
            "(add-hook 'kill-emacs-hook (lambda () (princ (buffer-string))))",
            "sub/first file.txt",
            "second.txt",
        ],
        "beta\n",
    );
    files.check(&["-Q", "--batch", "new file.txt", "--eval",
                  "(prin1 (list (file-name-nondirectory buffer-file-name) (buffer-string) (file-exists-p buffer-file-name)))"],
                "(\"new file.txt\" \"\" nil)");
    assert!(!files.0.join("new file.txt").exists());
}
#[test]
fn execute_alias_works() {
    let (o, _e, code) = remacs(&["--batch", "--execute", "(princ 7)"], "");
    assert_eq!(o, "7");
    assert_eq!(code, 0);
}

#[test]
fn load_missing_file_errors() {
    let (_o, _e, code) = remacs(&["--batch", "-l", "/nonexistent/x.el"], "");
    assert_ne!(code, 0);
}

#[test]
fn quit_flow_via_throw() {
    let (_o, e, code) = remacs(&["--batch", "--eval", "(catch 'zz (throw 'zz 5))"], "");
    assert_eq!(code, 0);
    let _ = e;
}

// Inspect printable terminal output, including names split by SGR changes.
// CSI commands and OSC titles are control data, not rendered buffer names.
fn terminal_text(output: &[u8]) -> String {
    let mut text = Vec::new();
    let mut bytes = output.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != 0x1b {
            text.push(byte);
            continue;
        }
        match bytes.next() {
            Some(b'[') => {
                for byte in bytes.by_ref() {
                    if (0x40..=0x7e).contains(&byte) {
                        break;
                    }
                }
            }
            Some(b']') => {
                let mut escape = false;
                for byte in bytes.by_ref() {
                    if byte == 7 || (escape && byte == b'\\') {
                        break;
                    }
                    escape = byte == 0x1b;
                }
            }
            Some(0x20..=0x2f) => {
                for byte in bytes.by_ref() {
                    if (0x30..=0x7e).contains(&byte) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    String::from_utf8_lossy(&text).into_owned()
}

#[test]
fn pty_frame_detection_ignores_ansi_sequences() {
    let split_name = b"----- *scr\x1b[0match*   L1 C0  [sel]";
    assert!(!String::from_utf8_lossy(split_name).contains("scratch"));
    assert!(terminal_text(split_name).contains("*scratch*"));
    assert_eq!(
        terminal_text(b"\x1b]0;*scratch*\x07\x1b[2Jloading\x1b[0m"),
        "loading"
    );
    assert_eq!(terminal_text(b"\x1b]0;title\x1b\\\x1b(Btext"), "text");
    assert!(!terminal_text(b"*scr\x1b[0").contains("*scratch*"));
}

struct PtyTranscript(std::path::PathBuf);
impl PtyTranscript {
    fn text(&self) -> String {
        terminal_text(&std::fs::read(&self.0).expect("read PTY transcript"))
    }
}
impl Drop for PtyTranscript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct PtyChild(std::process::Child);
impl Drop for PtyChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn recover_session_restores_unsaved_text_after_forced_exit() {
    let fixture = FileArgumentFixture::new();
    let file = fixture.0.join("original.txt");
    std::fs::write(&file, "on disk").unwrap();
    let mut file_options = std::fs::OpenOptions::new();
    file_options.write(true);
    file_options.open(&file).unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10))
        .unwrap();
    let setup = r#"
        (setq auto-save-file-name-transforms nil
              auto-save-list-file-prefix (expand-file-name "sessions/.saves-"))"#;
    let producer = format!(r#"(progn {setup}
        (setq auto-save-list-file-name (concat auto-save-list-file-prefix "fixture~"))
        (find-file (expand-file-name "original.txt"))
        (erase-buffer)
        (insert "未保存の本文")
        (auto-save-mode 1)
        (setq-local buffer-auto-save-file-name "relative-recovery-copy")
        (with-current-buffer (get-buffer-create "temporary recovery draft")
          (insert "ファイル未指定の下書き")
          (auto-save-mode 1))
        (let ((conflict (expand-file-name "conflict.txt"))
              (auto-save-visited-file-name t))
          (write-region "starting contents" nil conflict nil 'silent)
          (set-file-times conflict (seconds-to-time 10))
          (with-current-buffer (find-file-noselect conflict)
            (auto-save-mode 1)
            (erase-buffer)
            (insert "競合時の編集")
            (with-temp-buffer
              (write-region "external edit" nil conflict nil 'silent)
              (set-file-times conflict (seconds-to-time 20)))
            (do-auto-save t t)))
        (do-auto-save t)
        (with-current-buffer "temporary recovery draft"
          (rename-buffer "renamed recovery draft"))
        (write-region "ready" nil (expand-file-name "ready") nil 'silent)
        (sleep-for 60))"#);
    let mut child = PtyChild(Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(&fixture.0)
        .args(["-Q", "--batch", "--eval", &producer])
        .spawn().unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while !fixture.0.join("ready").exists() {
        assert!(child.0.try_wait().unwrap().is_none(), "auto-save producer exited early");
        assert!(std::time::Instant::now() < deadline, "auto-save producer did not finish");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    child.0.kill().unwrap();
    child.0.wait().unwrap();

    let alternate = fixture.0.join("alternate-copy");
    std::fs::write(&alternate, "別の自動保存").unwrap();
    let session_file = fixture.0.join("sessions/.saves-fixture~");
    let records = std::fs::read_to_string(&session_file).unwrap();
    let original_record = records.lines().find(|line| line.ends_with("/original.txt")).unwrap();
    let mut session = std::fs::OpenOptions::new()
        .append(true)
        .open(session_file)
        .unwrap();
    writeln!(session, "{}\n{}", original_record, alternate.display()).unwrap();
    drop(session);

    let reader = format!(r#"(progn {setup}
        (require 'cl-lib)
        (setq auto-save-file-name-transforms
              (list (list ".*" (expand-file-name "different-auto-save-directory/") t)))
        (let ((qa-recovery-original-file (expand-file-name "original.txt"))
              (qa-recovery-conflict-file (expand-file-name "conflict.txt"))
              recovered-files copies
              (session (concat auto-save-list-file-prefix "fixture~")))
          (recover-session)
          (unless (dired-goto-file session)
            (error "Session missing from the recovery listing"))
          (cl-letf (((symbol-function 'map-y-or-n-p)
                     (lambda (prompt action entries &rest _)
                       (setq recovered-files (mapcar #'car entries))
                       (dolist (entry entries)
                         (unless (string-match-p (regexp-quote (car entry)) (funcall prompt entry))
                           (error "Recovery prompt omitted the file name"))
                         (funcall action entry)
                         (when (equal (car entry) qa-recovery-original-file)
                           (push (with-current-buffer (get-file-buffer qa-recovery-original-file) (buffer-string))
                                 copies)))))
                    ((symbol-function 'read-answer) (lambda (&rest _) "yes")))
            (recover-session-finish))
          (let ((buffer (get-file-buffer qa-recovery-original-file)))
            (unless (and buffer (with-current-buffer buffer
                                  (and (equal (buffer-string) "別の自動保存")
                                       (buffer-modified-p))))
              (error "Session recovery did not restore the unsaved buffer")))
          (unless (equal copies '("別の自動保存" "未保存の本文"))
            (error "Distinct auto-save records were conflated: %S" copies))
          (let* ((draft-file (car (delete qa-recovery-conflict-file
                                         (delete qa-recovery-original-file recovered-files))))
                 (draft (and draft-file (get-file-buffer draft-file))))
            (unless (and draft (with-current-buffer draft
                                 (and (equal (buffer-string) "ファイル未指定の下書き")
                                      (buffer-modified-p))))
              (error "Session recovery did not restore the renamed draft")))
          (let ((conflict (get-file-buffer qa-recovery-conflict-file)))
            (unless (and conflict (with-current-buffer conflict
                                    (and (equal (buffer-string) "競合時の編集")
                                         (buffer-modified-p))))
              (error "Session recovery did not restore the conflicting edit")))))"#);
    let output = Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(&fixture.0)
        .args(["-Q", "--batch", "--eval", &reader])
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "on disk");
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("conflict.txt")).unwrap(),
        "external edit"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "opens a controlling terminal; run under a descendant-aware guard"]
fn pty_quits_a_synchronous_process_on_first_or_second_control_g() {
    run_pty_quit_modes(["once", "twice"]);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "opens a controlling terminal; run under a descendant-aware guard"]
fn pty_quits_active_lisp_without_losing_queued_keys() {
    run_pty_quit_modes(["evaluation", "command"]);
}

#[cfg(target_os = "macos")]
fn run_pty_quit_modes(modes: impl IntoIterator<Item = &'static str>) {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/sync_process_quit.py");
    for mode in modes {
        let output = Command::new("python3")
            .arg(&script)
            .arg(mode)
            .arg(env!("CARGO_BIN_EXE_remacs"))
            .output()
            .expect("run synchronous-process PTY fixture");
        assert!(output.status.success(), "{mode}: {}", String::from_utf8_lossy(&output.stderr));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "opens a controlling terminal; run under a descendant-aware guard"]
fn pty_redisplays_and_retains_committed_synchronous_output() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/sync_process_display.py");
    for mode in [
        "region",
        "detect",
        "inhibit",
        "quit-live",
        "quit-small",
        "quit-buffered",
    ] {
        let output = Command::new("python3")
            .arg(&script)
            .arg(mode)
            .arg(env!("CARGO_BIN_EXE_remacs"))
            .output()
            .expect("run synchronous-process redisplay fixture");
        assert!(output.status.success(), "{mode}: {}", String::from_utf8_lossy(&output.stderr));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "mounts a temporary disk image; run under a descendant-aware guard"]
fn macos_rename_file_across_volumes_preserves_files_and_metadata() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/rename_cross_volume.py");
    let output = Command::new("python3")
        .arg(&script)
        .arg(env!("CARGO_BIN_EXE_remacs"))
        .output()
        .expect("run cross-volume rename fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "spawns a daemon with a private Unix socket; run under a descendant-aware guard"]
fn macos_daemon_serves_clients_and_cleans_up_its_socket() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/daemon_server.py");
    for (mode, shutdown) in [("--fg-daemon=", "signal"), ("--daemon", "client"), ("--bg-daemon=", "client")] {
        let output = Command::new("python3")
            .arg(&script)
            .arg(env!("CARGO_BIN_EXE_remacs"))
            .arg(mode)
            .arg("")
            .arg(shutdown)
            .output()
            .expect("run daemon server fixture");
        assert!(output.status.success(), "{mode}: {}", String::from_utf8_lossy(&output.stderr));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "uses GNU emacsclient and controlling terminals; run under a descendant-aware guard"]
fn macos_daemon_keeps_two_pty_clients_independent() {
    macos_daemon_pty_check("daemon_tty.py");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "uses GNU emacsclient and controlling terminals; run under a descendant-aware guard"]
fn macos_daemon_delivers_quit_during_busy_pty_commands() {
    macos_daemon_pty_check("daemon_tty_quit.py");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "uses GNU emacsclient and controlling terminals; run under a descendant-aware guard"]
fn macos_daemon_restores_and_resumes_a_pty_client() {
    macos_daemon_pty_check("daemon_tty_suspend.py");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "uses foreground job control on a private PTY; run under a descendant-aware guard"]
fn macos_terminal_suspends_and_resumes_as_a_foreground_job() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/local_tty_suspend.py");
    let output = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_remacs"))
        .output()
        .expect("run local terminal suspend fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "opens a controlling terminal; run under a descendant-aware guard"]
fn macos_terminal_initializes_lisp_keymaps_and_handles_bracketed_paste() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/local_tty_setup.py");
    for option in [None, Some("--late-reply"), Some("--stdin-tty")] {
        let output = Command::new("python3")
            .arg("-B")
            .arg(&script)
            .arg(env!("CARGO_BIN_EXE_remacs"))
            .args(option)
            .output()
            .expect("run local terminal setup fixture");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
}

#[cfg(target_os = "macos")]
fn macos_daemon_pty_check(script: &str) {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support")
        .join(script);
    let mut command = Command::new("python3");
    command.arg("-B").arg(script).arg(env!("CARGO_BIN_EXE_remacs"));
    if let Some(client) = std::env::var_os("REMACS_EMACSCLIENT") {
        command.arg(client);
    }
    let output = command.output().expect("run daemon terminal fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
#[ignore = "opens native AppKit frames; run under a descendant-aware guard"]
fn macos_daemon_opens_client_frames_and_keeps_listening_after_they_close() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/daemon_gui.py");
    for mode in ["--fg-daemon", "--bg-daemon"] {
        let output = Command::new("python3")
            .arg("-B")
            .arg(&script)
            .arg(env!("CARGO_BIN_EXE_remacs"))
            .arg(mode)
            .output()
            .expect("run daemon GUI fixture");
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn batch_terminal_option_redirects_to_the_requested_pty() {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};

    let mut master_fd = -1;
    let mut slave_fd = -1;
    let mut name = [0; libc::PATH_MAX as usize];
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                name.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    let mut master = unsafe { std::fs::File::from_raw_fd(master_fd) };
    let _slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap();

    let (stdout, stderr, code) = remacs(
        &[
            "-Q",
            "--batch",
            &format!("--terminal={path}"),
            "--eval",
            "(princ \"terminal-probe\")",
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.is_empty(), "output escaped the selected terminal: {stdout}");
    let mut readable = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut readable, 1, 1000) }, 1);
    // Keep the slave open until the buffered bytes have been read on macOS.
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0);
    assert_eq!(
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    let mut received = [0; b"terminal-probe".len()];
    master.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"terminal-probe");
}

/// Drive the real interactive loop through a pseudo-terminal (the
/// `script` utility allocates one). Types text, runs M-x, searches
/// with isearch, then quits with C-x C-c. Skipped when `script` is
/// unavailable.
#[test]
fn pty_editor_smoke() {
    let script = match Command::new("script")
        .args(["-q", "/dev/null", "true"])
        .output()
    {
        Ok(_) => true,
        Err(_) => false,
    };
    if !script {
        eprintln!("skipping: `script` unavailable");
        return;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let transcript = PtyTranscript(std::env::temp_dir().join(format!(
        "remacs-pty-{}-{nonce}.log",
        std::process::id()
    )));
    let output = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&transcript.0)
        .unwrap();
    let fixture = FileArgumentFixture::new();
    let report = fixture.0.join("startup-result");
    std::fs::write(
        fixture.0.join("early-init.el"),
        ";;; -*- lexical-binding: t; -*-\n(defvar qa-tty-phases '(early))\n\
         (add-hook 'before-init-hook (lambda () (push 'before qa-tty-phases)))\n",
    ).unwrap();
    std::fs::write(
        fixture.0.join("init.el"),
        r#";;; -*- lexical-binding: t; -*-
           (push 'init qa-tty-phases)
           (setq inhibit-startup-screen t)
           (defvar qa-tty-response (read-string "Startup input: "))
           (add-hook 'after-init-hook (lambda () (push 'after qa-tty-phases)))
           (add-hook 'window-setup-hook
                     (lambda ()
                       (setq global-mode-string '("tag" (:eval "-live")))
                       (set-window-margins nil 3 4)
                       (setq-local mode-line-format
                                   '("%b QA<%12M>END" mode-line-format-right-align "QA-RIGHT"))
                       (let ((styled (format-mode-line
                                      '(:propertize "Label" mouse-face highlight help-echo "Tip")
                                      'bold)))
                         (write-region
                          (prin1-to-string (list (reverse qa-tty-phases) qa-tty-response
                                                 (file-name-nondirectory early-init-file)
                                                 window-system init-file-debug
                                                 (format-mode-line '((4 "α") ":" (:eval "OK")) 0)
                                                 (let ((mode-name "Mode %b"))
                                                   (format-mode-line "%2m/%s" 0))
                                                 (let ((global-mode-string '("α" (:eval "Z"))))
                                                   (format-mode-line
                                                    '("a%-" "%5M/" (5 . "xy") "/"
                                                      (nil "wrong" "OK") "/" [ignored]) 0))
                                                 (let ((resize-mini-windows t)
                                                       (max-mini-window-height 3))
                                                   (message "%s" (make-string 200 ?q))
                                                   (let ((height (window-total-height (minibuffer-window))))
                                                     (let ((inhibit-message t)) (message "discard"))
                                                     (let ((length (length (current-message))))
                                                       (message nil)
                                                       (list height length
                                                             (window-total-height (minibuffer-window))
                                                             (current-message)))))
                                                 (get-text-property 0 'face styled)
                                                 (get-text-property 0 'mouse-face styled)
                                                 (get-text-property 0 'help-echo styled)))
                          nil (getenv "REMACS_TTY_STARTUP_RESULT") nil 'silent))))
"#,
    ).unwrap();
    let mut cmd = Command::new("script");
    // Headless runners give script a 0x0 PTY. Set the geometry that
    // this split-window / mode-line test actually requires; otherwise
    // the clamped 10x3 screen truncates "scratch" before the wait below.
    cmd.args([
        "-q",
        "/dev/null",
        "/bin/sh",
        "-c",
        "stty rows 24 cols 80 && exec \"$1\" -nw --debug-init --init-directory \"$2\"",
        "remacs-pty",
        env!("CARGO_BIN_EXE_remacs"),
        fixture.0.to_str().unwrap(),
    ])
    .env("REMACS_TTY_STARTUP_RESULT", &report)
    .env("TERM", "xterm-256color")
    .stdin(Stdio::piped())
    .stdout(output.try_clone().unwrap())
    .stderr(output);
    let mut child = PtyChild(cmd.spawn().expect("spawn script"));
    let mut stdin = child.0.stdin.take().unwrap();
    // A regular file keeps inherited pipe writers from blocking collection.
    // Wait for the initial frame (the *scratch* mode line).  Under
    // parallel test load the ~30s prelude can stretch past 60s;
    // 120s still bounds a wedged first-render loop.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut answered = false;
    let left_mode_line = "*scratch* QA<tag-live    >END";
    let right_mode_line = "QA-RIGHT";
    let spacing = " ".repeat(80 - left_mode_line.len() - right_mode_line.len());
    let mode_line = format!("{left_mode_line}{spacing}{right_mode_line}");
    loop {
        let text = transcript.text();
        if !answered && text.contains("Startup input:") {
            stdin.write_all(b"ready\r").unwrap();
            answered = true;
        }
        if text.contains(&mode_line) && report.is_file() {
            break;
        }
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!("editor exited before its first frame: {status}\n{text}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the first rendered frame\n{text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        std::fs::read_to_string(&report).unwrap(),
        "((early before init after) \"ready\" \"early-init.el\" nil t \"α   :OK\" \"Mode %b/no process\" \"a--αZ   /xy   /OK/*invalid*\" (3 200 1 nil) bold highlight \"Tip\")"
    );
    let invalid_command = b"\x1bxxdescrib\r";
    let keys: Vec<&[u8]> = vec![
        b"hello",
        b"\x15\x35z",      // C-u 5 z (universal/digit-argument path)
        b"\x1b-\x33x",     // M-- 3 x (negative-argument path)
        b"\x182",          // C-x 2 (split-window-below)
        b"\x18o",          // C-x o (other-window)
        b"\x18bbb\r",      // C-x b bb RET (switch-to-buffer)
        b"\x1b:(+ 1 2)\r", // M-: eval-expression
        b"\x13el",         // C-s el (isearch, stay in search)
        b"\x13",           // C-s again (repeat-forward dispatch)
        b"\x7f",           // DEL (isearch pop)
        b"\x06",           // C-f inside isearch (ReDispatch path)
        b"\x13z",          // C-s z (re-enter isearch)
        b"\r",             // RET exits isearch
        "あ".as_bytes(),   // unbound multibyte char → self-insert
        b"\x1e",           // C-^ (unbound control char)
        b"\x07",           // C-g
        b"\x0b",           // C-k (kill-line)
        b"\x19",           // C-y (yank)
        b"\x1by",          // M-y (yank-pop)
        b"\x1f",           // C-/ (undo)
        b"\x0c",           // C-l (recenter-top-bottom)
        b"\x08k\x06",      // C-h k C-f (describe-key)
        b"\x15\x07",       // C-u C-g (abort prefix arg)
        // GNU `read-extended-command' passes require-match=t to
        // `completing-read', so a name with no matching command is
        // refused on RET ("No match" + reprompt) — abort that read
        // with C-g like a real user would.
        invalid_command,            // M-x xdescrib RET → refused
        b"\x07",                     // C-g aborts the M-x minibuffer
        b"\x1bxdescribe-bindings\r", // M-x describe-bindings RET
        b"\x18\x03",                 // C-x C-c
    ];
    for k in keys {
        stdin.write_all(k).unwrap();
        if k == invalid_command {
            // An early C-g can interrupt the previous Lisp command before
            // the prompt starts. Wait until this read actually rejects RET.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let text = transcript.text();
                if text.contains("No match") {
                    break;
                }
                assert!(child.0.try_wait().unwrap().is_none(), "editor exited\n{text}");
                assert!(std::time::Instant::now() < deadline, "no completion refusal\n{text}");
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    drop(stdin);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "editor did not exit after C-x C-c\n{}",
            transcript.text()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let text = transcript.text();
    assert!(
        text.contains("*scratch*"),
        "expected a rendered frame, got: {}",
        text.chars().take(400).collect::<String>()
    );
    assert!(status.success());
}
