//! Alternate GNU spellings share parsing without rewriting argv or operands.
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "remacs-cli-forms-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("lib")).unwrap();
        for name in ["payload.el", "-eval", "--eval=(princ 8)", "--"] {
            std::fs::write(root.join(name), "(princ 7)\n").unwrap();
        }
        std::fs::write(
            root.join("lib/qa230-library.el"),
            "(defvar qa230-value 7)\n(provide 'qa230-library)\n",
        )
        .unwrap();
        Self(root)
    }

    fn check(&self, args: &[&str], expected: &str, error: Option<&str>) {
        if let Some(gnu) = std::env::var_os("GNU_EMACS") {
            let result = Command::new(gnu)
                .current_dir(&self.0)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                result.status.code(),
                Some(if error.is_some() { 255 } else { 0 }),
                "{args:?}"
            );
            let stdout = String::from_utf8_lossy(&result.stdout);
            if let Some(condition) = error {
                assert_eq!(stdout.split("\nError:").next().unwrap(), expected);
                assert!(
                    format!("{stdout}{}", String::from_utf8_lossy(&result.stderr))
                        .contains(condition)
                );
            } else {
                assert_eq!(stdout, expected);
            }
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
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert_eq!(
                result.status.code(),
                Some(if error.is_some() { 255 } else { 0 }),
                "source={source}, {args:?}: {stderr}"
            );
            assert_eq!(
                String::from_utf8_lossy(&result.stdout),
                expected,
                "source={source}: {stderr}"
            );
            if let Some(condition) = error {
                assert!(stderr.contains(condition), "{stderr}");
            }
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn gnu_startup_handles_custom_switches_positions_and_insert() {
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join("lib/日本語 file.txt"), "one\ntwo\nabcd\n").unwrap();
    std::fs::write(fixture.0.join("lib/insert.txt"), "X").unwrap();
    fixture.check(
        &[
            "-Q", "--batch", "--module-assertions", "--kill",
            "--eval",
            r#"(progn (defvar argi)
                 (setq qa-cli-seen nil
                       command-line-functions
                       (list (lambda () (when (equal argi "--qa-hook")
                                          (push (pop command-line-args-left) qa-cli-seen) t)))
                       command-switch-alist
                       (list (cons "-qa-take" (lambda (name)
                                                (push (list name (pop argv)) qa-cli-seen))))))"#,
            "-qa-take", "first", "--qa-hook", "second", "--chdir=lib",
            "+3:2", "--visit", "日本語 file.txt", "--insert=insert.txt",
            "--eval",
            r#"(prin1 (list (nreverse qa-cli-seen) (buffer-name) (line-number-at-pos)
                            (current-column) (buffer-string)
                            (member "--module-assertions" command-line-args)
                            (member "--batch" command-line-args)))"#,
        ],
        "(((\"-qa-take\" \"first\") \"second\") \"日本語 file.txt\" 3 1 \"one\ntwo\naXbcd\n\" nil nil)",
        None,
    );
}

#[test]
fn missing_initial_directory_fails_before_lisp_boot() {
    let fixture = Fixture::new();
    let gnu = std::env::var_os("GNU_EMACS");
    let remacs = std::ffi::OsStr::new(env!("CARGO_BIN_EXE_remacs"));
    for executable in gnu.as_deref().into_iter().chain([remacs]) {
        let output = Command::new(executable)
            .current_dir(&fixture.0)
            .args(["--batch", "--eval", "(princ 1)", "-chdir", "absent"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("Can't chdir to absent: No such file or directory")
        );
    }
}

#[cfg(unix)]
#[test]
fn changing_directory_keeps_the_relative_launchers_invocation_directory() {
    let fixture = Fixture::new();
    let launch = fixture.0.join("launcher");
    std::fs::create_dir(&launch).unwrap();
    let gnu = std::env::var_os("GNU_EMACS");
    let remacs = std::ffi::OsStr::new(env!("CARGO_BIN_EXE_remacs"));
    for (index, executable) in gnu.as_deref().into_iter().chain([remacs]).enumerate() {
        let relative = PathBuf::from(format!("launcher/editor-{index}"));
        std::os::unix::fs::symlink(executable, fixture.0.join(&relative)).unwrap();
        let result = Command::new(relative)
            .current_dir(&fixture.0)
            .env("REMACS_TEST_LAUNCH", &launch)
            .env("REMACS_TEST_WORK", fixture.0.join("lib"))
            .args(["-Q", "--batch", "--chdir", "lib", "--eval",
                   r#"(prin1 (list (file-equal-p invocation-directory (getenv "REMACS_TEST_LAUNCH"))
                                   (file-equal-p command-line-default-directory (getenv "REMACS_TEST_WORK"))))"#])
            .output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(result.stdout, b"(t t)");
    }
}

#[test]
fn native_cache_uses_the_init_directory_and_environment_search_order() {
    let fixture = Fixture::new();
    let gnu = std::env::var_os("GNU_EMACS");
    let remacs = std::ffi::OsStr::new(env!("CARGO_BIN_EXE_remacs"));
    for executable in gnu.as_deref().into_iter().chain([remacs]) {
        let result = Command::new(executable)
            .current_dir(&fixture.0)
            .env("EMACSNATIVELOADPATH", std::env::join_paths(["first", "", "second"]).unwrap())
            .env_remove("LISP_PRELOADED")
            .args(["-Q", "--batch", "--init-directory=lib", "--eval", r#"
                (let* ((cache (expand-file-name "lib/eln-cache/"))
                       (paths native-comp-eln-load-path)
                       (source (expand-file-name "lib/qa230-library.el"))
                       (output (comp-el-to-eln-filename source)))
                  (prin1 (list (equal (butlast paths)
                                      (list cache (expand-file-name "second") (expand-file-name "first")))
                               (equal paths startup--original-eln-load-path)
                               (not (eq paths startup--original-eln-load-path))
                               (equal (file-name-directory output)
                                      (expand-file-name (concat comp-native-version-dir "/") cache))
                               (or (not (native-comp-available-p))
                                   (and (equal output (native-compile source))
                                        (file-exists-p output))))))"#,
                   "--eval", r#"(let* ((source (expand-file-name "lib/qa230-library.el"))
                                       (bytecode (concat source "c"))
                                       (text-quoting-style 'straight))
                                  (byte-compile-file source)
                                  (set-file-times bytecode (seconds-to-time 100))
                                  (load bytecode nil t)
                                  (let ((force-load-messages t)) (load bytecode nil t)))"#])
            .output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(result.stdout, b"(t t t t t)", "{executable:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("qa230-library.el' newer than byte-compiled file; using older file"), "{stderr}");
        assert!(stderr.contains("qa230-library.elc (compiled; note, source file is newer)..."), "{stderr}");
    }
}

#[test]
fn invalid_module_option_is_reported_before_later_actions() {
    Fixture::new().check(
        &[
            "-Q",
            "--batch",
            "--eval",
            "(princ 1)",
            "--module-assertions=x",
            "--eval",
            "(princ 2)",
        ],
        "",
        Some("Unknown option"),
    );
}

#[test]
fn direct_startup_load_honors_installed_native_trampolines() {
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join("body.el"), ";;; -*- lexical-binding: t; -*-\n(princ 'body)\n").unwrap();
    for (enabled, expected) in [("nil", "body"), ("t", "advisedbody")] {
        let setup = format!(
            "(progn (setq native-comp-enable-subr-trampolines {enabled}
                          qa-cli-original-load (symbol-function 'load))
                    (fset 'load (lambda (&rest arguments)
                                  (princ 'advised) (apply qa-cli-original-load arguments))))"
        );
        fixture.check(
            &["--init-directory", fixture.0.to_str().unwrap(), "-Q", "--batch", "--eval", &setup,
              "-l", "body.el"],
            expected, None,
        );
    }
}

#[test]
fn eval_and_execute_aliases_and_inline_values_read_one_object() {
    let fixture = Fixture::new();
    for flag in ["-eval", "-execute"] {
        fixture.check(&["-Q", "--batch", flag, "(princ 7) (princ 8)"], "7", None);
    }
    for flag in [
        "--eval=(princ 7) (princ 8)",
        "--execute=(princ 7) (princ 8)",
    ] {
        fixture.check(&["-Q", "--batch", flag], "7", None);
    }
    fixture.check(&["-Q", "--batch", "--eval=(princ \"a=b\")"], "a=b", None);
}

#[test]
fn load_and_funcall_aliases_do_not_consume_a_following_action() {
    let fixture = Fixture::new();
    fixture.check(
        &[
            "-Q",
            "--batch",
            "-load",
            "payload.el",
            "--eval",
            "(princ 8)",
        ],
        "78",
        None,
    );
    fixture.check(
        &["-Q", "--batch", "--load=payload.el", "--eval", "(princ 8)"],
        "78",
        None,
    );
    for option in [vec!["-funcall", "qa230-f"], vec!["--funcall=qa230-f"]] {
        let mut args = vec!["-Q", "--batch", "--eval", "(defun qa230-f () (princ 7))"];
        args.extend(option);
        args.extend(["--eval", "(princ 8)"]);
        fixture.check(&args, "78", None);
    }
}

#[test]
fn directory_and_script_single_hyphen_aliases_work() {
    let fixture = Fixture::new();
    fixture.check(
        &[
            "-Q",
            "--batch",
            "-directory",
            "lib",
            "--eval",
            "(progn (require 'qa230-library) (princ qa230-value))",
        ],
        "7",
        None,
    );
    fixture.check(&["-Q", "--batch", "-script", "payload.el"], "7", None);
}

#[test]
fn original_spellings_remain_in_argv_and_live_queue_forms_are_decoded() {
    let fixture = Fixture::new();
    fixture.check(&["-Q", "--batch", "-eval", "(prin1 (list (and (member \"-eval\" command-line-args) t) (not (member \"--eval\" command-line-args))))"], "(t t)", None);
    fixture.check(&["-Q", "--batch", "--eval=(let (seen) (dolist (arg command-line-args) (when (string-prefix-p \"--eval=\" arg) (setq seen t))) (prin1 (list seen (not (member \"--eval\" command-line-args)))))"], "(t t)", None);
    fixture.check(
        &[
            "-Q",
            "--batch",
            "--eval",
            "(setq command-line-args-left '(\"-execute\" \"(princ 7)\" \"--eval=(princ 8)\"))",
            "--eval",
            "(princ :stale)",
        ],
        "78",
        None,
    );
}

#[test]
fn flag_shaped_operands_and_files_after_separator_are_not_normalized() {
    let fixture = Fixture::new();
    fixture.check(
        &["-Q", "--batch", "--load", "-eval", "--eval", "(princ 8)"],
        "78",
        None,
    );
    fixture.check(&["-Q", "--batch", "-load", "--eval=(princ 8)"], "7", None);
    fixture.check(
        &["-Q", "--batch", "-load", "--", "-eval", "(princ 8)"],
        "78",
        None,
    );
    fixture.check(
        &[
            "-Q",
            "--batch",
            "--eval",
            "(add-hook 'kill-emacs-hook (lambda () (princ (buffer-string))))",
            "--",
            "-eval",
            "--eval=(princ 8)",
        ],
        "(princ 7)\n",
        None,
    );
}

#[test]
fn empty_inline_eval_values_are_not_missing_operands() {
    let fixture = Fixture::new();
    for flag in ["--eval=", "--execute="] {
        fixture.check(
            &["-Q", "--batch", flag, "--eval", "(kill-emacs 17)"],
            "",
            Some("end-of-file"),
        );
    }
}

#[test]
fn startup_flag_aliases_are_options_instead_of_visited_files() {
    let fixture = Fixture::new();
    for flag in ["-quick", "-no-init-file", "--no-init-file"] {
        let expression = format!("(prin1 (null (get-file-buffer (expand-file-name {flag:?}))))");
        fixture.check(&["--batch", flag, "--eval", &expression], "t", None);
    }
}

#[test]
fn version_alias_uses_the_existing_fast_path() {
    let canonical = Command::new(env!("CARGO_BIN_EXE_remacs"))
        .arg("--version")
        .output()
        .unwrap();
    let alias = Command::new(env!("CARGO_BIN_EXE_remacs"))
        .arg("-version")
        .output()
        .unwrap();
    assert!(canonical.status.success() && alias.status.success());
    assert_eq!(alias.stdout, canonical.stdout);
    assert!(String::from_utf8_lossy(&alias.stdout).starts_with("remacs "));
}
