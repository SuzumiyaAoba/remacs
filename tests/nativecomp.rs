//! Regression tests for native compilation (crates/runtime/src/lisp/builtins/comp.rs):
//! cc-emitted .eln shared objects, the em_obj handle API, trampoline
//! dispatch, .eln naming, and the comp-* primitive surface.
//! Tests skip when no C compiler is available (native-comp-available-p
//! nil — same contract as a --without-native-compilation GNU build).

mod common;
use common::ev_err;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct NativeTestDirectory(PathBuf);
impl Drop for NativeTestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

thread_local! {
    static DIRECTORY: NativeTestDirectory = {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let root = std::env::temp_dir().join(format!(
                "remacs-native-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => break NativeTestDirectory(root),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("creating native test directory: {error}"),
            }
        }
    };
}

fn ev(source: &str) -> String {
    let directory = DIRECTORY.with(|dir| dir.0.clone());
    common::ev(&format!(
        "(setq native-comp-eln-load-path (list {directory:?})
               temporary-file-directory (file-name-as-directory {directory:?}))\n{source}"
    ))
}

fn avail() -> bool {
    common::ev("(native-comp-available-p)") == "t"
}

/// Write a scratch .el file and return its path.
fn scratch(name: &str, body: &str) -> String {
    let p = DIRECTORY.with(|dir| dir.0.join(name));
    std::fs::write(&p, body).unwrap();
    p.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[test]
fn failed_link_preserves_previous_native_output() {
    use std::os::unix::fs::PermissionsExt;
    let root = DIRECTORY.with(|dir| dir.0.clone());
    let compiler = scratch("failing-cc", r#"#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        --version) echo "test C compiler"; exit 0 ;;
        -dM) printf '#define %s 1\n' "$QA_CPU_MACRO"; exit 0 ;;
    esac
done
while test "$#" -gt 1; do
    if test "$1" = -o; then
        printf attempted > "$QA_LINK_ATTEMPT"
        printf partial > "$2"
        exit 1
    fi
    shift
done
exit 1
"#);
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o700)).unwrap();
    scratch("input.el", ";;; -*- lexical-binding: t; -*-\n(defun qa-keep-native () 42)\n");
    let existing = scratch("unit.eln", "previous unit");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(&root)
        .env("REMACS_CC", compiler)
        .env("QA_CPU_MACRO", if cfg!(target_arch = "aarch64") { "__aarch64__" } else { "__x86_64__" })
        .env("QA_LINK_ATTEMPT", root.join("link-attempt"))
        .args(["-Q", "--batch", "--init-directory", ".", "--eval",
               r#"(prin1 (condition-case err (native-compile "input.el" "unit.eln") (error (car err))))"#])
        .output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"error");
    assert_eq!(std::fs::read(root.join("link-attempt")).unwrap(), b"attempted");
    assert_eq!(std::fs::read(existing).unwrap(), b"previous unit");
    assert!(!std::fs::read_dir(root).unwrap().any(|entry|
        entry.unwrap().file_name().to_string_lossy().starts_with(".remacs-eln-")));
}

// ---------------------------------------------------------------
// availability / feature / version surface
// ---------------------------------------------------------------

#[test]
fn availability_and_feature() {
    assert_eq!(
        ev("(list (featurep 'native-compile) (featurep 'native-comp))"),
        "(t nil)"
    );
    if !avail() {
        return;
    }
    assert!(ev("comp-native-version-dir").contains(env!("REMACS_TARGET")));
    // remacs emits C via cc — no libgccjit, so nil like a
    // --without-native-compilation check on the jit version.
    assert_eq!(ev("(comp-libgccjit-version)"), "nil");
    assert_eq!(ev("(comp-native-compiler-options-effective-p)"), "t");
    assert_eq!(ev("(comp-native-driver-options-effective-p)"), "t");
    // Entry points are Lisp wrappers (defun), like GNU's comp.el.
    assert_eq!(ev("(fboundp 'native-compile)"), "t");
    assert_eq!(ev("(fboundp 'native-compile-async)"), "t");
    assert_eq!(ev("(fboundp 'native-compile-directory)"), "t");
    assert_eq!(ev("(fboundp 'batch-native-compile)"), "t");
}

#[test]
fn bundled_compiler_bytecode_retains_native_bridges() {
    assert_eq!(ev(r#"
      (let ((compile (symbol-function 'native-compile))
            (async (symbol-function 'native-compile-async))
            (source-only (and (getenv "REMACS_NO_ELC") t)))
        (require 'comp)
        (require 'comp-run)
        (list (eq compile (symbol-function 'native-compile))
              (eq async (symbol-function 'native-compile-async))
              (or source-only
                  (byte-code-function-p (symbol-function 'comp--remacs-lisp-native-compile)))
              (or source-only
                  (byte-code-function-p (symbol-function 'native--compile-async)))))"#),
        "(t t t t)");
}

#[test]
fn batch_bootstrap_shares_compilation_and_writes_the_requested_artifacts() {
    if !avail() {
        return;
    }
    let root = DIRECTORY.with(|dir| dir.0.clone());
    for disabled in [true, false] {
        let work = root.join(if disabled { "byte-only" } else { "byte-and-native" });
        let system = work.join("native-system");
        let user = work.join("native-user");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::create_dir(&user).unwrap();
        let trace = work.join("compile.log");
        let source = work.join("fixture.el");
        std::fs::write(&source, r#";;; -*- lexical-binding: t; -*-
(eval-when-compile
  (write-region "eval\n" nil (getenv "QA_NATIVE_BOOT_TRACE") t 'silent))
(defmacro qa-bootstrap-offset ()
  (write-region "expand\n" nil (getenv "QA_NATIVE_BOOT_TRACE") t 'silent)
  40)
(defun qa-bootstrap-add (x &optional y)
  "Add a value to X. 日本語。" (interactive "p")
  (+ x (or y (qa-bootstrap-offset))))
(defun qa-bootstrap-byte (x) (declare (speed -1)) (qa-bootstrap-add x))
(setq qa-bootstrap-observed (native-comp-function-p (symbol-function 'qa-bootstrap-add)))
(defun qa-bootstrap-capture (x &rest xs) (lambda () (cons x xs)))
"#).unwrap();

        let launch = || {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"));
            command.current_dir(&work).args(["-Q", "--batch", "--init-directory", "."]);
            command
        };
        let paths = format!("(setq native-comp-eln-load-path (list {user:?} {system:?}))");
        let built = launch()
            .env("NATIVE_DISABLED", if disabled { "1" } else { "0" })
            .env("QA_NATIVE_BOOT_TRACE", &trace)
            .env_remove("LISP_PRELOADED")
            .args(["--eval", &paths, "-f", "batch-byte+native-compile"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        assert_eq!(std::fs::read_to_string(trace).unwrap(), "eval\nexpand\n");
        let bytecode = source.with_extension("elc");
        assert!(bytecode.is_file());
        assert!(std::fs::read_dir(user).unwrap().next().is_none());

        let mut artifacts = vec![(bytecode, "nil")];
        if disabled {
            assert!(std::fs::read_dir(&system).unwrap().next().is_none());
        } else {
            let version = std::fs::read_dir(&system).unwrap().next().unwrap().unwrap().path();
            let mut files = std::fs::read_dir(version).unwrap();
            let native = files.next().unwrap().unwrap().path();
            assert_eq!(native.extension().unwrap(), "eln");
            assert!(files.next().is_none());
            artifacts.push((native, "t"));
        }

        for (artifact, native) in artifacts {
            let loaded = launch().arg("--load").arg(artifact).args(["--eval", r#"
              (prin1 (list (qa-bootstrap-add 2) (qa-bootstrap-add 2 3) (qa-bootstrap-byte 2)
                           (funcall (qa-bootstrap-capture 1 2 3)) qa-bootstrap-observed
                           (native-comp-function-p (symbol-function 'qa-bootstrap-add))
                           (byte-code-function-p (symbol-function 'qa-bootstrap-byte))
                           (func-arity 'qa-bootstrap-add) (interactive-form 'qa-bootstrap-add)
                           (string-prefix-p "Add a value to X. 日本語。"
                                            (documentation 'qa-bootstrap-add t))))"#])
                .output()
                .unwrap();
            assert!(loaded.status.success(), "{}", String::from_utf8_lossy(&loaded.stderr));
            assert_eq!(String::from_utf8(loaded.stdout).unwrap(),
                       format!("(42 5 42 (1 2 3) {native} {native} t (1 . 2) (interactive \"p\") t)"));
        }
    }
}

#[test]
fn bytecode_only_native_units_preserve_phase_and_work_after_cold_load() {
    if !avail() {
        return;
    }
    let root = DIRECTORY.with(|dir| dir.0.clone());
    let source = scratch("bytecode-unit.el", r#";;; -*- lexical-binding: t; native-comp-speed: -1; -*-
(require 'cl-lib)
(eval-when-compile
  (write-region (prin1-to-string (list (bound-and-true-p comp-native-compiling)
                                     (bound-and-true-p byte-native-compiling)))
                nil (getenv "QA_NATIVE_BYTECODE_PHASE") t 'silent))
(defun qa-owned-bytecode-unit (x) (cl-the fixnum (1+ x)))
"#);
    for use_hooks in [false, true] {
        let suffix = if use_hooks { "hooks" } else { "direct" };
        let output = root.join(format!("bytecode-{suffix}.eln"));
        let trace = root.join(format!("bytecode-{suffix}.log"));
        let compile = format!("(native-compile {source:?} {output:?})");
        let compile = if use_hooks {
            format!(
                "(progn (require 'comp) (let ((comp-running-batch-compilation t)
                         (comp-post-pass-hooks '((comp--final ignore)))) {compile}))"
            )
        } else {
            compile
        };
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
            .current_dir(&root)
            .env("QA_NATIVE_BYTECODE_PHASE", &trace)
            .args(["-Q", "--batch", "--init-directory", ".", "--eval", &compile])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(std::fs::read_to_string(trace).unwrap(), "(t t)");

        let run = format!(
            "(let ((unit (native-elisp-load {output:?})))
               (prin1 (list (featurep 'comp)
                            (equal (native-comp-unit-file unit) {output:?})
                            (byte-code-function-p (symbol-function 'qa-owned-bytecode-unit))
                            (qa-owned-bytecode-unit 41))))"
        );
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
            .current_dir(&root)
            .args(["-Q", "--batch", "--init-directory", ".", "--eval", &run])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(result.stdout, b"(nil t t 42)");
    }
}

#[test]
fn file_native_compilation_respects_speed_declarations_and_opt_outs() {
    if !avail() {
        return;
    }
    let ordinary = scratch("ordinary.el", r#";;; -*- lexical-binding: t; -*-
(defun qa-native (x) (* x 2))
(defun qa-byte (x) "バイトコードの文書。" (declare (speed -1)) (* x 2))
(setq qa-load-ci (1+ (or (bound-and-true-p qa-load-ci) 0)))
"#);
    let mixed = scratch("mixed.el", r#";;; -*- lexical-binding: t; native-comp-speed: -1; -*-
(defun qa-native (x) (declare (speed 2)) (* x 2))
(defun qa-byte (x) (* x 2))
(defmacro qa-byte-macro () (declare (speed -1)) 42)
"#);
    let no_native = scratch("no-native.el", ";;; -*- lexical-binding: t; no-native-compile: t; -*-\n(ignore 1)\n");
    let no_byte = scratch("no-byte.el", ";;; -*- lexical-binding: t; no-byte-compile: t; -*-\n(ignore 1)\n");
    assert_eq!(ev(&format!(r#"
      (defun qa-test-kinds ()
        (list (native-comp-function-p (symbol-function 'qa-native))
              (byte-code-function-p (symbol-function 'qa-byte))
              (qa-native 21) (qa-byte 21)))
      (let* ((native (make-temp-file "native-" nil ".eln"))
             (byte (make-temp-file "byte-" nil ".eln"))
             (mixed (make-temp-file "mixed-" nil ".eln"))
             (skip (expand-file-name "skip.eln" temporary-file-directory)))
        (list
         (progn (load (native-compile {ordinary:?} native) nil t) (qa-test-kinds))
         (let ((native-comp-speed -1))
           (load (native-compile {ordinary:?} byte) nil t)
           (list (qa-test-kinds) (documentation 'qa-byte) qa-load-ci))
         (progn (load (native-compile {mixed:?} mixed) nil t)
                (list (qa-test-kinds)
                      (byte-code-function-p (cdr (symbol-function 'qa-byte-macro)))
                      (eval '(qa-byte-macro))))
         (native-compile {no_native:?} skip) (native-compile {no_byte:?} skip)
         (file-exists-p skip)))"#)),
        "((t t 42 42) ((nil t 42 42) \"バイトコードの文書。\n\n(fn X)\" 2) ((t t 42 42) t 42) nil nil nil)");
}

#[cfg(unix)]
#[test]
fn native_compilation_passes_settings_to_the_c_driver() {
    use std::os::unix::fs::PermissionsExt;

    if !avail() || !std::path::Path::new("/usr/bin/cc").is_file() {
        return;
    }
    let root = DIRECTORY.with(|dir| dir.0.clone());
    let compiler = scratch("recording-cc", r#"#!/bin/sh
for arg in "$@"; do
    if test "$arg" = -o; then
        printf '%s\n' "$@" > "$QA_CC_ARGS"
        break
    fi
done
exec /usr/bin/cc "$@"
"#);
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o700)).unwrap();
    scratch("input.el", ";;; -*- lexical-binding: t; native-comp-speed: 0; native-comp-debug: 2; -*-\n(defun qa-cc-options () 42)\n");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(&root)
        .env("REMACS_CC", compiler)
        .env("QA_CC_ARGS", root.join("cc-args"))
        .args(["-Q", "--batch", "--init-directory", ".", "--eval", r#"
          (let ((native-comp-speed 3)
                (native-comp-compiler-options '("-DQA_COMPILER_OPTION=1"))
                (native-comp-driver-options '("-Wl,-rpath,/tmp/remacs-native-option")))
            (load (expand-file-name (native-compile "input.el" "unit.eln")) nil t)
            (prin1 (qa-cc-options)))"#])
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"42");
    let args = std::fs::read_to_string(root.join("cc-args")).unwrap();
    for option in ["-O0", "-g", "-DQA_COMPILER_OPTION=1", "-Wl,-rpath,/tmp/remacs-native-option"] {
        assert!(args.lines().any(|arg| arg == option), "{args}");
    }
    assert!(!args.lines().any(|arg| arg == "-O3"), "{args}");
    assert!(std::fs::read_to_string(root.join("unit.c")).unwrap().contains("remacs_eln_init_v4"));
}

#[test]
fn old_native_api_prefix_remains_loadable_without_a_function_limit() {
    if !avail() {
        return;
    }
    let source = scratch("legacy-api-prefix.c", r#"
#include <stdio.h>

typedef unsigned long long em_obj;
typedef unsigned long em_env;
typedef em_obj (*entry_fn)(const void *, em_env, const em_obj *, long);
struct old_api {
  em_obj (*nil)(em_env);
  em_obj (*t)(em_env);
  em_obj (*integer)(em_env, long long);
  void *unused_prefix[14];
  long (*defsubr)(const void *, em_env, long, const void *);
};
struct old_desc {
  const char *name; unsigned long name_len;
  unsigned int min, max; entry_fn entry;
  const char *doc; unsigned long doc_len;
  const char *arglist; unsigned long arglist_len;
  const char *iform; unsigned long iform_len;
  const char *sexp; unsigned long sexp_len;
};
static em_obj legacy_entry(const void *api, em_env env, const em_obj *args, long count) {
  return ((const struct old_api *)api)->integer(env, 37);
}
static em_obj alternate_entry(const void *api, em_env env, const em_obj *args, long count) {
  return ((const struct old_api *)api)->integer(env, 73);
}
int remacs_eln_init(const void *api, em_env env, long unit) {
  for (unsigned int index = 0; index < 8300; ++index) {
    char name[64];
    int length = snprintf(name, sizeof name, "qa-legacy-native-%u", index);
    if (length < 0 || (size_t) length >= sizeof name)
      return 1;
    struct old_desc desc = {
      name, (unsigned long) length, 0, 0, index % 2 ? alternate_entry : legacy_entry,
      "Legacy native function", sizeof "Legacy native function" - 1,
      "nil", 3, 0, 0, 0, 0
    };
    if (((const struct old_api *)api)->defsubr(api, env, unit, &desc) != 0)
      return 1;
  }
  return 0;
}
"#);
    let output = std::path::Path::new(&source).with_extension("eln");
    let compiler = std::env::var("REMACS_CC").unwrap_or_else(|_| "cc".into());
    let status = std::process::Command::new(compiler)
        .args(["-shared", "-fPIC", "-x", "c", &source, "-o"])
        .arg(&output).status().unwrap();
    assert!(status.success());
    assert_eq!(
        ev(&format!(
            r#"(progn
                   (native-elisp-load {output:?})
                   (let ((first (symbol-function 'qa-legacy-native-0))
                         (last (symbol-function 'qa-legacy-native-8299)))
                     (list (qa-legacy-native-0)
                           (qa-legacy-native-8299)
                           (funcall first)
                           (apply last nil)
                           (funcall (byte-compile '(lambda () (qa-legacy-native-8299))))
                           (not (eq first last))
                           (native-comp-function-p last)
                           (documentation last))))"#
        )),
        "(37 73 37 73 73 t t \"Legacy native function\")"
    );
}

#[test]
fn interleaved_threads_preserve_native_handles_and_constant_contexts() {
    if !avail() {
        return;
    }
    let path = scratch(
        "threads196.el",
        r#";;; -*- lexical-binding: t; -*-
(defun nc196-a (x)
  (let ((saved (vector x "alpha")))
    (thread-yield)
    (list (aref saved 0) (eq (aref saved 1) "alpha"))))
(defun nc196-b (x)
  (let ((saved (vector x "beta")))
    (thread-yield)
    (list (aref saved 0) (eq (aref saved 1) "beta"))))
"#,
    );
    assert_eq!(
        ev(&format!(
            "(progn (native-elisp-load (native-compile {path:?})) \
          (let ((a (make-thread (lambda () (nc196-a 11)))) \
                (b (make-thread (lambda () (nc196-b 22))))) \
            (thread-yield) (thread-yield) \
            (list (thread-join a) (thread-join b) \
              (native-comp-function-p (symbol-function 'nc196-a)) \
              (native-comp-function-p (symbol-function 'nc196-b)))))"
        )),
        "((11 t) (22 t) t t)"
    );
}

#[test]
fn dropping_a_suspended_native_worker_unwinds_across_the_c_boundary() {
    if !avail() {
        return;
    }
    let path = scratch(
        "drop-thread196.el",
        "(defun nc196-drop () (thread-yield) 7)\n",
    );
    let output = std::path::Path::new(&path).with_extension("eln");
    struct RemoveOutput(std::path::PathBuf);
    impl Drop for RemoveOutput {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _remove_output = RemoveOutput(output.clone());
    // ev drops its interpreter before returning. The worker is still
    // suspended inside generated C, so its stack must be unwound safely.
    assert_eq!(
        ev(&format!(
            "(progn (native-elisp-load (native-compile {path:?} {output:?})) \
          (make-thread (lambda () (nc196-drop))) \
          (thread-yield) 'paused)"
        )),
        "paused"
    );
}

#[test]
fn native_feature_name_does_not_depend_on_runtime_compiler() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("remacs-no-compiler-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
        .env("PATH", &root)
        .env_remove("REMACS_CC")
        .env_remove("EMACSLOADPATH")
        .env_remove("REMACS_NO_ELC")
        .args(["-Q", "--batch", "--eval",
            "(prin1 (list (featurep 'native-compile) (featurep 'native-comp) (native-comp-available-p)
                          native-comp-jit-compilation native-comp-enable-subr-trampolines))"])
        .output().unwrap();
    let _ = std::fs::remove_dir_all(root);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "(t nil nil nil nil)");
}

// ---------------------------------------------------------------
// .eln naming (GNU's <base>-<md5(truename)>-<md5(contents)>.eln)
// ---------------------------------------------------------------

#[test]
fn eln_filename_shape() {
    if !avail() {
        return;
    }
    let p = scratch("shape1.el", "(defun shape1 (x) x)\n");
    // <base>-8hex-8hex.eln
    assert_eq!(
        ev(&format!(
            "(string-match \"-[0-9a-f]\\\\{{8\\\\}}-[0-9a-f]\\\\{{8\\\\}}\\\\.eln\\\\'\" \
                            (comp-el-to-eln-rel-filename {p:?}))"
        )),
        "6"
    );
    // Deterministic for same file.
    assert_eq!(
        ev(&format!(
            "(equal (comp-el-to-eln-rel-filename {p:?}) \
                    (comp-el-to-eln-rel-filename {p:?}))",
        )),
        "t"
    );
    // Content change → different content hash.
    let p2 = scratch("shape2.el", "(defun shape2 (x) x)\n");
    assert_eq!(
        ev(&format!(
            "(equal (comp-el-to-eln-rel-filename {p:?}) \
                    (comp-el-to-eln-rel-filename {p2:?}))"
        )),
        "nil"
    );
}

// ---------------------------------------------------------------
// compile a file → load → run real native code
// ---------------------------------------------------------------

#[test]
fn compile_load_run_file() {
    if !avail() {
        return;
    }
    let src = concat!(
        "(defun nc-add (a b) (+ a b))\n",
        "(defun nc-fib (n) (if (< n 2) n (+ (nc-fib (- n 1)) (nc-fib (- n 2)))))\n",
        "(defun nc-loop (n) (let ((acc 0)) (while (> n 0) (setq acc (+ acc n)) (setq n (1- n))) acc))\n",
    );
    let p = scratch("run1.el", src);
    let r = ev(&format!(
        "(progn (let ((eln (native-compile {p:?}))) \
                   (native-elisp-load eln)) \
                (list (nc-add 3 4) (nc-fib 10) (nc-loop 10) \
                      (native-comp-function-p (symbol-function 'nc-add)) \
                      (subrp (symbol-function 'nc-add))))"
    ));
    assert_eq!(r, "(7 55 55 t t)");
}

#[test]
fn obsolete_macro_aliases_compile_with_keywords() {
    if !avail() {
        return;
    }
    let source = r#";;; -*- lexical-binding: t; -*-
(defun nc-pushnew-alias ()
  (let ((xs '("a" "b")) (ys '((1 . a) (2 . b))))
    (pushnew (copy-sequence "a") xs :test 'equal)
    (pushnew '(1 . c) ys :key 'car)
    (list xs ys)))
"#;
    let path = scratch("legacy-macro-alias.el", source);
    assert_eq!(
        ev(&format!(
            "(progn (require 'cl) \
               (native-elisp-load (native-compile {path:?})) \
               (list (nc-pushnew-alias) \
                     (native-comp-function-p (symbol-function 'nc-pushnew-alias))))"
        )),
        "(((\"a\" \"b\") ((1 . a) (2 . b))) t)"
    );
}

#[test]
fn optional_rest_letstar() {
    if !avail() {
        return;
    }
    let src = concat!(
        "(defun nc-opt (a &optional b (c 10) &rest r) (list a b c r))\n",
        "(defun nc-star (a) (let* ((b (+ a 1)) (c (* b 2))) (list a b c)))\n",
    );
    let p = scratch("opt1.el", src);
    assert_eq!(
        ev(&format!(
            "(progn (native-elisp-load (native-compile {p:?})) \
                    (list (nc-opt 1) (nc-opt 1 2) (nc-opt 1 2 3 4 5) (nc-star 3)))"
        )),
        "((1 nil 10 nil) (1 2 10 nil) (1 2 3 (4 5)) (3 4 8))"
    );
}

#[test]
fn compile_lambda_object() {
    if !avail() {
        return;
    }
    assert_eq!(
        ev(
            "(let ((f (native-compile (lambda (x y) (list x y (+ x y)))))) \
             (list (funcall f 2 5) (native-comp-function-p f) (subrp f) (cl-type-of f)))"
        ),
        "((2 5 7) t t native-comp-function)"
    );
    // By symbol: replaces the function cell with the native subr.
    assert_eq!(
        ev("(progn (defun nc-sym (n) (* n n)) \
                    (native-compile 'nc-sym) \
                    (list (nc-sym 9) (native-comp-function-p \
                          (symbol-function 'nc-sym))))"),
        "(81 t)"
    );
}

// ---------------------------------------------------------------
// eval-trampoline fallback (unwind forms) + defmacro
// ---------------------------------------------------------------

#[test]
fn fallback_and_macro() {
    if !avail() {
        return;
    }
    let src = concat!(
        "(defun nc-err (x) (condition-case e (/ x 0) (arith-error 'caught)))\n",
        "(defmacro nc-mx (x) `(1+ ,x))\n",
        "(defun nc-use-mx (y) (nc-mx y))\n",
    );
    let p = scratch("fb1.el", src);
    assert_eq!(
        ev(&format!(
            "(progn (native-elisp-load (native-compile {p:?})) \
                    (list (nc-err 5) (macrop 'nc-mx) (nc-use-mx 10) (nc-mx 42)))"
        )),
        "(caught t 11 43)"
    );
}

// ---------------------------------------------------------------
// metadata: unit, lambda list, signature, documentation
// ---------------------------------------------------------------

#[test]
fn metadata_surface() {
    if !avail() {
        return;
    }
    let src = concat!(
        "(defun nc-doc (a b) \"Doc string.\" (+ a b))\n",
        "(defun nc-cmd (n) (interactive \"p\") (* n n))\n",
    );
    let p = scratch("meta1.el", src);
    let r = ev(&format!(
        "(progn (native-elisp-load (native-compile {p:?})) \
                (let ((f (symbol-function 'nc-doc))) \
                  (list (subr-native-lambda-list f) \
                        (native-comp-unit-file (subr-native-comp-unit f)) \
                        (documentation 'nc-doc) \
                        (interactive-form 'nc-cmd) \
                        (commandp 'nc-cmd))))"
    ));
    assert!(r.contains("(a b)"), "arglist: {r}");
    assert!(r.contains(".eln"), "unit file: {r}");
    assert!(r.contains("Doc string."), "doc: {r}");
    assert!(r.contains("(interactive \"p\")"), "iform: {r}");
    assert!(r.ends_with("t)"), "commandp: {r}");
    // Built-in subr → t (not a lambda list).
    assert_eq!(ev("(subr-native-lambda-list (symbol-function 'car))"), "t");
    // comp--subr-signature takes the subr object and matches GNU:
    // "NAME(MIN . MAX)" (a symbol signals `(wrong-type-argument subrp)').
    assert_eq!(
        ev("(comp--subr-signature (symbol-function 'car))"),
        "\"car(1 . 1)\""
    );
    assert_eq!(
        ev("(comp--subr-signature (symbol-function 'apply))"),
        "\"apply(1 . many)\""
    );
}

// ---------------------------------------------------------------
// error paths
// ---------------------------------------------------------------

#[test]
fn error_paths() {
    if !avail() {
        return;
    }
    // Missing source file: the first pass's `insert-file-contents' error
    // with the input appended (GNU-verified).
    assert_eq!(
        ev("(condition-case e (native-compile \"/nonexistent-dir-zz/nope.el\") (error e))"),
        "(file-missing \"Opening input file\" \"No such file or directory\" \
\"/nonexistent-dir-zz/nope.el\" \"/nonexistent-dir-zz/nope.el\")"
    );
    // Neither a function nor a file name.
    assert_eq!(
        ev("(condition-case e (native-compile 42) (error e))"),
        "(native-compiler-error \"Not a function symbol or file\" 42)"
    );
    // Loading a non-.eln file errors cleanly.
    let p = scratch("noteln.txt", "hello");
    assert_eq!(
        ev_err(&format!("(native-elisp-load {p:?})")),
        "native-lisp-load-failed"
    );
    // native-comp-function-p of ordinary objects.
    assert_eq!(ev("(native-comp-function-p 'car)"), "nil");
    assert_eq!(ev("(native-comp-function-p (lambda (x) x))"), "nil");
    // comp--register-subr on a bad c-name errors, doesn't crash.
    let src = "(defun nc-z (x) x)\n";
    let p2 = scratch("z1.el", src);
    assert_eq!(
        ev(&format!(
            "(progn (native-elisp-load (native-compile {p2:?})) \
                    (condition-case e \
                        (comp--register-subr 'zz \"no_such_sym\" 0 0 nil nil \
                          (subr-native-comp-unit (symbol-function 'nc-z))) \
                      (error 'boom)))"
        )),
        "boom"
    );
}

/// Remacs-specific handle callbacks also have to stop at their first error.
/// GNU does not serialize quoted markers or rebuild fallback closures this way.
#[test]
fn failed_read_and_fallback_eval_abort() {
    if !avail() {
        return;
    }
    assert_eq!(
        ev(r#"
          (defvar nc-error-side nil)
          (let* ((dir (make-temp-file "remacs-native-callback-errors-" t))
                 (user-emacs-directory dir)
                 (native-comp-eln-load-path (list dir)))
            (unwind-protect
                (let* ((read-fn
                        (native-compile
                         (eval (list 'lambda nil (list 'quote (make-marker))
                                     '(setq nc-error-side 'after-read)) t)
                         (expand-file-name "read.eln" dir)))
                       (eval-fn
                        (native-compile
                         '(lambda () (unwind-protect
                                         (setq nc-error-side 'fallback-body) nil))
                         (expand-file-name "eval.eln" dir)))
                       (old (symbol-function 'make-interpreted-closure))
                       (read-error (condition-case err (funcall read-fn)
                                     (error (car err))))
                       eval-error)
                  (unwind-protect
                      (progn
                        (fset 'make-interpreted-closure
                              (lambda (&rest ignored) (error "native-closure-stop")))
                        (setq eval-error (condition-case err (funcall eval-fn)
                                           (error err))))
                    (fset 'make-interpreted-closure old))
                  (list (native-comp-function-p read-fn)
                        (native-comp-function-p eval-fn)
                        read-error eval-error nc-error-side
                        (funcall (native-compile '(lambda () (identity nil))
                                                 (expand-file-name "nil.eln" dir)))))
              (delete-directory dir t)))
          "#),
        "(t t invalid-read-syntax (error \"native-closure-stop\") nil nil)"
    );
}

fn run_async_script(body: &str) -> String {
    let root = DIRECTORY.with(|dir| dir.0.clone());
    let script = scratch("async-test.el", &format!(r#";;; -*- lexical-binding: t; -*-
(require 'comp-run)
(setq native-comp-eln-load-path (list (expand-file-name "cache"))
      temporary-file-directory default-directory
      native-comp-async-jobs-number 1
      native-comp-async-report-warnings-errors nil)
(defvar qa-async-done nil)
(add-hook 'native-comp-async-all-done-hook (lambda () (setq qa-async-done t)))
(defun qa-async-wait ()
  (let ((deadline (+ (float-time) 85)))
    (while (and (not qa-async-done) (< (float-time) deadline))
      (accept-process-output nil 0.05)))
  (unless qa-async-done
    (error "Async compilation did not finish: %s"
           (with-current-buffer comp-async-buffer-name (buffer-string))))
  (setq qa-async-done nil))
{body}"#));
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(root)
        .args(["-Q", "--batch", "--init-directory", ".", "-l", &script])
        .output()
        .expect("start async compiler fixture");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn native_file_compilation_runs_requested_pass_hooks() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (require 'comp)
          (prin1
           (mapcar
            (lambda (batch)
              (let* ((source (expand-file-name "pass-input.el"))
                     (output (make-temp-file "pass-output-" nil ".eln"))
                     (trace (make-temp-file "pass-effects-"))
                     (comp-running-batch-compilation batch)
                     (events nil)
                     (comp-post-pass-hooks
                      (mapcar (lambda (pass)
                                (list pass (lambda (_) (push (list pass (type-of comp-ctxt)) events))))
                              '(comp--spill-lap comp--limplify comp--final))))
                (with-temp-file source
                  (insert ";;; -*- lexical-binding: t; -*-\n"
                          (format "(eval-when-compile (write-region \"once\\n\" nil %S t 'silent))\n" trace)
                          "(defun qa-output-hook-test (x) (1+ x))\n"))
                (native-elisp-load (native-compile source output))
                (list (with-temp-buffer
                        (insert-file-contents trace)
                        (split-string (buffer-string) "\n" t))
                      (nreverse events)
                      (native-comp-function-p (symbol-function 'qa-output-hook-test))
                      (qa-output-hook-test 41))))
            '(nil t)))"#),
        concat!(
            "(((\"once\") ((comp--spill-lap comp-ctxt) (comp--limplify comp-ctxt) (comp--final comp-ctxt)) t 42) ",
            "((\"once\") ((comp--spill-lap comp-ctxt) (comp--limplify comp-ctxt) (comp--final comp-ctxt)) t 42))",
        ),
    );
}

#[test]
fn native_compilation_emits_values_from_the_final_limple_blocks() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (require 'comp)
          (prin1
           (mapcar
            (lambda (rewrite)
              (let* ((source (expand-file-name "limple-input.el"))
                     (output (make-temp-file "limple-output-" nil ".eln"))
                     (comp-running-batch-compilation t)
                     (native-comp-speed 2)
                     (changes 0)
                     (comp-post-pass-hooks
                      (when rewrite
                        (list
                         (list 'comp--limplify
                               (lambda (_)
                                 (maphash
                                  (lambda (_ function)
                                    (when (memq (intern (symbol-name (comp-func-name function)))
                                                '(qa-limple-constant qa-limple-branch))
                                      (maphash
                                       (lambda (_ block)
                                         (dolist (instruction (comp-block-insns block))
                                           (when (and (eq (car-safe instruction) 'setimm)
                                                      (equal (nth 2 instruction) 41))
                                             (comp--add-const-to-relocs 42)
                                             (setcar (nthcdr 2 instruction) 42)
                                             (setq changes (1+ changes)))))
                                       (comp-func-blocks function))))
                                  (comp-ctxt-funcs-h comp-ctxt))))))))
                (with-temp-file source
                  (insert ";;; -*- lexical-binding: t; -*-\n"
                          "(defun qa-limple-constant () 41)\n"
                          "(defun qa-limple-branch (&optional flag) (if flag 41 17))\n"
                          "(defun qa-limple-call (value) (1+ value))\n"))
                (load (native-compile source output) nil t)
                (list changes
                      (native-comp-function-p (symbol-function 'qa-limple-constant))
                      (native-comp-function-p (symbol-function 'qa-limple-branch))
                      (qa-limple-constant) (qa-limple-branch t) (qa-limple-branch)
                      (qa-limple-call 8))))
            '(nil t)))"#),
        "((0 t t 41 41 17 9) (2 t t 42 42 17 9))",
    );
}

#[test]
fn native_compilation_calls_the_primitive_with_the_final_limple_operands() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (require 'comp)
          (let* ((source (expand-file-name "limple-call.el"))
                 (output (make-temp-file "limple-call-" nil ".eln"))
                 (native-comp-speed 2)
                 (native-comp-compiler-options '("-Wall" "-Wunused-but-set-variable" "-Werror"))
                 (comp-running-batch-compilation t)
                 (native-comp-enable-subr-trampolines nil)
                 (changes 0)
                 (comp-post-pass-hooks
                  (list
                   (list 'comp--limplify
                         (lambda (_)
                           (maphash
                            (lambda (_ function)
                              (when (equal (symbol-name (comp-func-name function)) "qa-limple-add")
                                (maphash
                                 (lambda (_ block)
                                   (dolist (instruction (comp-block-insns block))
                                     (when (and (eq (car-safe instruction) 'setimm)
                                                (equal (nth 2 instruction) 41))
                                       (comp--add-const-to-relocs 42)
                                       (setcar (nthcdr 2 instruction) 42)
                                       (setq changes (1+ changes)))))
                                 (comp-func-blocks function))))
                            (comp-ctxt-funcs-h comp-ctxt)))))))
            (with-temp-file source
              (insert ";;; -*- lexical-binding: t; -*-\n"
                      "(defun qa-limple-add (value) (+ value 41))\n"
                      "(defun qa-limple-fixed () 10)\n"))
            (load (native-compile source output) nil t)
            (let* ((original (symbol-function '+))
                   (plain (qa-limple-add 58))
                   (after-fset (unwind-protect
                                   (progn (fset '+ (lambda (&rest _) 777))
                                          (qa-limple-add 58))
                                 (fset '+ original)))
                   (with-trampoline
                    (let ((native-comp-enable-subr-trampolines t))
                      (unwind-protect
                          (progn (fset '+ (lambda (&rest _) 777))
                                 (qa-limple-add 58))
                        (fset '+ original)))))
              (prin1 (list changes (native-comp-function-p (symbol-function 'qa-limple-add))
                           plain after-fset with-trampoline (qa-limple-fixed)))))"#),
        "(1 t 100 100 777 10)",
    );
}

#[test]
fn native_compilation_restores_dynamic_arguments_after_limple_execution() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (require 'comp)
          (let* ((source (expand-file-name "limple-dynamic.el"))
                 (output (make-temp-file "limple-dynamic-" nil ".eln"))
                 (native-comp-speed 2)
                 (comp-running-batch-compilation t)
                 (changes 0)
                 (events nil)
                 (comp-post-pass-hooks
                  (list
                   (list 'comp--limplify
                         (lambda (_)
                           (maphash
                            (lambda (_ function)
                              (when (equal (symbol-name (comp-func-name function)) "qa-limple-dynamic")
                                (maphash
                                 (lambda (_ block)
                                   (dolist (instruction (comp-block-insns block))
                                     (when (and (eq (car-safe instruction) 'setimm)
                                                (equal (nth 2 instruction) 41))
                                       (comp--add-const-to-relocs 42)
                                       (setcar (nthcdr 2 instruction) 42)
                                       (setq changes (1+ changes)))))
                                 (comp-func-blocks function))))
                            (comp-ctxt-funcs-h comp-ctxt)))))))
            (with-temp-file source
              (insert ";;; -*- lexical-binding: nil; -*-\n"
                      "(defvar qa-limple-dynamic-arg 9)\n"
                      "(defun qa-limple-dynamic (qa-limple-dynamic-arg &optional qa-limple-extra &rest qa-limple-rest)\n"
                      "  (list (+ (symbol-value 'qa-limple-dynamic-arg) 41) qa-limple-extra qa-limple-rest))\n"))
            (load (native-compile source output) nil t)
            (let* ((watcher (lambda (_ value operation _where)
                              (push (list operation value) events)))
                   (answer (unwind-protect
                               (progn
                                 (add-variable-watcher 'qa-limple-dynamic-arg watcher)
                                 (list (qa-limple-dynamic 58)
                                       (qa-limple-dynamic 59 'given 'a 'b)
                                       (condition-case err
                                           (qa-limple-dynamic 'wrong)
                                         (error (car err)))))
                             (remove-variable-watcher 'qa-limple-dynamic-arg watcher))))
              (prin1 (list changes (native-comp-function-p (symbol-function 'qa-limple-dynamic))
                           answer (symbol-value 'qa-limple-dynamic-arg)
                           (boundp 'qa-limple-extra) (boundp 'qa-limple-rest)
                           (nreverse events)))))"#),
        concat!(
            "(1 t ((100 nil nil) (101 given (a b)) wrong-type-argument) 9 nil nil ",
            "((let 58) (unlet 9) (let 59) (unlet 9) (let wrong) (unlet 9)))",
        ),
    );
}

#[test]
fn native_function_compilation_runs_requested_pass_hooks() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (require 'comp)
          (defun qa-native-function-hook-named (value)
            "Named compiler hook fixture." (interactive "p") (+ value 5))
          (let* ((events nil)
                 (comp-post-pass-hooks
                  (mapcar (lambda (pass) (list pass (lambda (_) (push pass events))))
                          '(comp--spill-lap comp--limplify comp--final)))
                 (closure (let ((offset 2))
                            (lambda (&optional value) (+ (or value 40) offset)))))
            (prin1
             (mapcar
              (lambda (case)
                (setq events nil)
                (let* ((comp-running-batch-compilation (nth 2 case))
                       (function (native-compile (car case))))
                  (list (native-comp-function-p function)
                        (funcall function (cadr case)) (func-arity function)
                        (when (symbolp (car case))
                          (list (eq function (symbol-function (car case)))
                                (string-prefix-p "Named compiler hook fixture." (documentation function t))
                                (interactive-form function)))
                        (nreverse events))))
              (list (list '(lambda (value) (+ value 2)) 40 t)
                    (list closure 40 t)
                    (list closure 40 nil)
                    (list 'qa-native-function-hook-named 37 nil)))))"#),
        concat!(
            "((t 42 (1 . 1) nil (comp--spill-lap comp--limplify comp--final)) ",
            "(t 42 (0 . 1) nil (comp--spill-lap comp--limplify comp--final)) ",
            "(t 42 (0 . 1) nil (comp--spill-lap comp--limplify comp--final)) ",
            "(t 42 (1 . 1) (t t (interactive \"p\")) (comp--spill-lap comp--limplify comp--final)))",
        ),
    );
}

#[test]
fn async_file_toplevel() {
    if !avail() {
        return;
    }
    assert_eq!(run_async_script(r#"
      (defvar qa-async-count 0)
      (defvar qa-async-files nil)
      (add-hook 'native-comp-async-cu-done-functions
                (lambda (file) (push (file-name-nondirectory file) qa-async-files)))
      (let* ((source (expand-file-name "input.el"))
             (other (expand-file-name "skip.el"))
             (release (expand-file-name "release")))
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  (format "(eval-when-compile
                             (unless (and comp-no-spawn comp-async-compilation)
                               (error \"Expected a native compiler worker\"))
                             (while (not (file-exists-p %S)) (sleep-for 0.05)))\n" release)
                  "(defun qa-async-value () 42)\n"
                  "(setq qa-async-count (1+ qa-async-count))\n"))
        (with-temp-file other (insert "(ignore 1)\n"))
        (let* ((returned (native-compile-async (list source other) nil t "input\\.el\\'"))
               (before qa-async-count)
               (running (comp--async-runnings)))
          (write-region "release" nil release nil 'silent)
          (qa-async-wait)
          (prin1 (list returned before running qa-async-files qa-async-count
                       (qa-async-value)
                       (file-exists-p (comp-el-to-eln-filename source))
                       (file-exists-p (comp-el-to-eln-filename other))))))"#),
        "(nil 0 1 (\"input.el\") 1 42 t nil)");
}

#[test]
fn async_file_parse_errors() {
    if !avail() {
        return;
    }
    assert_eq!(run_async_script(r#"
      (let* ((source (expand-file-name "broken.el"))
             (next (expand-file-name "next.el")))
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  "(defun qa-async-prefix () 7)\n(\n"))
        (with-temp-file next
          (insert ";;; -*- lexical-binding: t; -*-\n(defun qa-async-next () 23)\n"))
        (let* ((output (comp-el-to-eln-filename source))
               (returned (native-compile-async (list next source) nil t)))
          (qa-async-wait)
          (prin1 (list returned (file-exists-p output)
                       (fboundp 'qa-async-prefix) (qa-async-next)))))"#),
        "(nil nil nil 23)");
}

#[test]
fn async_late_loading_preserves_redefinitions_and_skips_initializers() {
    if !avail() {
        return;
    }
    assert_eq!(run_async_script(r#"
      (defvar qa-async-count 0)
      (let ((source (expand-file-name "late.el")))
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  "(setq qa-async-count (1+ qa-async-count))\n"
                  "(defun qa-async-pending () 42)\n"
                  "(defun qa-async-replaced () 17)\n"))
        (byte-compile-file source)
        (load (concat source "c") nil t)
        (dolist (name '(qa-async-pending qa-async-replaced))
          (puthash name (symbol-function name) comp-deferred-pending-h))
        (native--compile-async source nil 'late)
        (fset 'qa-async-replaced (lambda () 99))
        (qa-async-wait)
        (prin1 (list qa-async-count
                     (native-comp-function-p (symbol-function 'qa-async-pending))
                     (qa-async-pending)
                     (native-comp-function-p (symbol-function 'qa-async-replaced))
                     (qa-async-replaced))))"#),
        "(1 t 42 nil 99)");
}

#[test]
fn late_loading_reopens_a_replaced_native_unit() {
    if !avail() {
        return;
    }
    let source = scratch("reopen.el", r#";;; -*- lexical-binding: t; -*-
(setq qa-reopen-inits (1+ qa-reopen-inits))
(defun qa-reopen-value () 42)
"#);
    assert_eq!(ev(&format!(r#"
      (defvar qa-reopen-inits 0)
      (let ((output (expand-file-name "reopen.eln" temporary-file-directory)))
        (load (native-compile {source:?} output) nil t)
        (let ((before (qa-reopen-value)))
          (with-temp-file {source:?}
            (insert ";;; -*- lexical-binding: t; -*-\n"
                    "(setq qa-reopen-inits (1+ qa-reopen-inits))\n"
                    "(defun qa-reopen-value () 84)\n"
                    "(defun qa-reopen-unbound () 63)\n"))
          (fset 'qa-reopen-value (byte-compile '(lambda () 7)))
          (puthash 'qa-reopen-value (symbol-function 'qa-reopen-value)
                   comp-deferred-pending-h)
          (comp--native-compile {source:?} t output)
          (let ((loaded (native-elisp-load output t)))
            (list before (qa-reopen-value) qa-reopen-inits
                  (native-comp-function-p (symbol-function 'qa-reopen-value))
                  (directory-files temporary-file-directory nil "^\\.remacs-reload-")
                  loaded (qa-reopen-unbound)))))"#)),
        "(42 84 1 t nil nil 63)");
}

#[test]
fn failed_late_native_registration_can_be_retried() {
    if !avail() {
        return;
    }
    assert_eq!(
        run_async_script(r#"
          (let* ((source (expand-file-name "retry.el"))
                 (output (expand-file-name "retry.eln"))
                 (name 'qa-native-late-retry)
                 (original (byte-compile '(lambda () 17)))
                 (comp-running-batch-compilation t))
            (with-temp-file source
              (insert ";;; -*- lexical-binding: t; -*-\n(defun qa-native-late-retry () 42)\n"))
            (fset name original)
            (puthash name original comp-deferred-pending-h)
            (comp--native-compile source t output)
            (unwind-protect
                (progn
                  (put name 'defalias-fset-function
                       (lambda (&rest _) (error "Intentional late registration failure")))
                  (let ((failure (condition-case err (native-elisp-load output t)
                                   (error (car err)))))
                    (prin1 (list failure (eq original (gethash name comp-deferred-pending-h))
                                 (eq original (symbol-function name))))))
              (put name 'defalias-fset-function nil))
            (let ((loaded (native-elisp-load output t)))
              (prin1 (list loaded (gethash name comp-deferred-pending-h)
                           (native-comp-function-p (symbol-function name)) (funcall name)))))"#),
        "(error t t)(nil nil t 42)",
    );
}

#[cfg(unix)]
#[test]
fn async_worker_is_reaped_on_accepted_editor_exit() {
    if !avail() {
        return;
    }
    let output = run_async_script(r#"
      (let ((source (expand-file-name "shutdown.el"))
            (started (expand-file-name "worker.pid")))
        (with-temp-file source (insert "(ignore 1)\n"))
        (setq native-comp-async-env-modifier-form
              `(progn
                 (write-region (number-to-string (emacs-pid)) nil ,started nil 'silent)
                 (sleep-for 60)))
        (native-compile-async source)
        (let ((deadline (+ (float-time) 80)))
          (while (and (not (file-exists-p started)) (< (float-time) deadline))
            (accept-process-output nil 0.05)))
        (with-temp-buffer
          (insert-file-contents started)
          (princ (buffer-string)))
        (kill-emacs 0))"#);
    let pid = output.parse::<libc::pid_t>().expect("worker pid");
    assert!(pid > 0);
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "worker {pid} is still running");
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

// This pins Remacs source-value preservation, not GNU native output parity:
// GNU 31.1's native serializer itself normalizes explicitly multibyte ASCII
// and raw-eight-bit constants to unibyte. Identical raw C bytes must still
// retain each source object's kind in Remacs's direct constant cache.
#[test]
fn direct_string_constants_preserve_source_kinds() {
    if !avail() {
        return;
    }
    assert_eq!(
        ev(
            r#"(let ((directory (make-temp-file "remacs-native-kinds-" t))
                    (results nil))
                (unwind-protect
                    (dolist (reverse-order '(nil t))
                      (let* ((values (list "" (string-to-multibyte "")
                                           "ascii" (string-to-multibyte "ascii")
                                           "\200\377" (string-to-multibyte "\200\377")))
                             (values (if reverse-order (reverse values) values))
                             (shape (lambda (s) (list (multibyte-string-p s)
                                                       (string-to-list s)
                                                       (string-bytes s))))
                             (wanted (mapcar shape values))
                             (fn (native-compile
                                  (eval (list 'lambda nil (cons 'list values)) t)
                                  (expand-file-name (if reverse-order "reverse.eln" "forward.eln")
                                                    directory)))
                             (first (funcall fn))
                             (second (funcall fn))
                             (stable t))
                        (dotimes (index 6)
                          (unless (eq (nth index first) (nth index second))
                            (setq stable nil)))
                        (push (list (native-comp-function-p fn)
                                    (equal (mapcar shape first) wanted)
                                    (equal (mapcar shape second) wanted)
                                    (not (eq first second)) stable)
                              results)))
                  (delete-directory directory t))
                results)"#
        ),
        "((t t t t t) (t t t t t))"
    );
}

#[test]
fn arbitrary_precision_arithmetic_survives_native_calls() {
    if !avail() {
        return;
    }
    assert_eq!(
        ev("(let* ((n (expt 2 130)) \
                   (f (native-compile (lambda (n) (list (1+ n) (- n) (* n n)))))) \
             (list (native-comp-function-p f) (mapcar #'number-to-string (funcall f n))))"),
        "(t (\"1361129467683753853853498429727072845825\" \"-1361129467683753853853498429727072845824\" \"1852673427797059126777135760139006525652319754650249024631321344126610074238976\"))"
    );
}

#[test]
fn compiling_an_instantiated_closure_keeps_its_lexical_value() {
    if !avail() {
        return;
    }
    // The Lisp compiler frontend starts a batch instance of the executable.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remacs"))
        .current_dir(DIRECTORY.with(|dir| dir.0.clone()))
        .args([
            "-Q",
            "--batch",
            "--init-directory",
            ".",
            "--eval",
            r#"(let* ((native-comp-eln-load-path (list default-directory))
                         (closure (eval '(let ((captured 7)) (lambda () captured)) t))
                         (native (native-compile closure (expand-file-name "captured.eln"))))
                    (prin1 (list (native-comp-function-p native) (funcall native))))"#,
        ])
        .output()
        .expect("compile the captured function");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"(t 7)");
}

#[test]
fn positioned_symbol_views_follow_native_state_changes() {
    if !avail() { return; }
    assert_eq!(ev(r#"(let ((directory (make-temp-file "remacs-native-position-" t))
                          (symbols-with-pos-enabled nil))
      (unwind-protect
          (let* ((p (position-symbol 'qa571-native 1))
                 (first (native-compile
                         (eval '(lambda (value)
                                  (setq symbols-with-pos-enabled t)
                                  (list (symbolp value) (eq value 'qa571-native))) t)
                         (expand-file-name "setter.eln" directory)))
                 (second (native-compile
                          (eval '(lambda (value)
                                   (list (eq value 'qa571-native)
                                         (let ((symbols-with-pos-enabled nil))
                                           (eq value 'qa571-native))
                                         (eq value 'qa571-native))) t)
                          (expand-file-name "binder.eln" directory))))
            (list (native-comp-function-p first) (funcall first p)
                  (funcall second p) (eq p 'qa571-native)))
        (delete-directory directory t)))"#),
      "(t (t t) (t nil t) t)");
}
