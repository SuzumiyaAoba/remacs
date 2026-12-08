//! An installed executable must locate its own libraries without the
//! checkout, current directory, or executable-relative source directories.
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Sandbox(PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn standalone_expression() -> String {
    let checkout = env!("CARGO_MANIFEST_DIR")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        r#"(progn
    (unless (consp load-path) (error "Empty standalone startup load-path"))
    (dolist (directory load-path)
      (unless (and (file-name-absolute-p directory) (file-directory-p directory))
        (error "Unusable standalone load directory: %S" directory)))
    (unless (locate-file "simple.el" load-path) (error "No core source on startup load-path"))
    (unless (and (equal (ucs-normalize-HFS-NFD-string "が") "か\u3099")
                 (equal (ucs-normalize-HFS-NFC-string "か\u3099") "が"))
      (error "Standalone Unicode normalization tables are incomplete"))
    (let ((load-path nil) (electric-quote-string 'standalone))
      (let* ((boot-surface
                (list (fboundp 'cl-loop)
                      (condition-case error (cl-loop return 1) (error (car error)))
                      (macroexpand '(cl-loop return 1))))
             (names '("simple" "subr-x" "cl-lib" "semantic/ctxt" "quail/emoji"))
             (paths (mapcar #'locate-library names))
             (descriptions (mapcar
                (lambda (path)
                  (list (file-name-absolute-p path) (file-readable-p path)
                        (not (string-prefix-p "{checkout}/" path)))) paths))
             (before (symbol-function 'replace-highlight)))
        (load (nth 1 paths) nil t)
        (let ((subrx-state (list (eq before (symbol-function 'replace-highlight))
                                electric-quote-string)))
          (load (locate-library "avl-tree") nil t)
          (load (nth 3 paths) nil t)
          (load (nth 4 paths) nil t)
          (load (car paths) nil t)
          (require 'cl-lib)
          (prin1 (list boot-surface descriptions subrx-state
                       (featurep 'avl-tree) (featurep 'semantic/ctxt) (featurep 'emoji)
                       (cl-loop for x from 1 to 3 collect x)
                       (locate-library "qa53-no-such-library")
                       (locate-library "simple" t)
                       (locate-library "simple" nil '("/qa53-no-path"))
                       (let* ((directory (expand-file-name "lisp"))
                              (file (expand-file-name "subr-x.el" directory))
                              (load-path (list directory)))
                         (make-directory directory)
                         (with-temp-file file (insert "(setq qa53-override 'user)\n"))
                         (let ((path (locate-library "subr-x")))
                           (load path nil t)
                           (list (equal path file) (bound-and-true-p qa53-override))))))))))"#
    )
}

fn run_standalone(no_elc: bool) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Sandbox(std::env::temp_dir().join(format!(
        "remacs-standalone-{}-{nonce}-{no_elc}",
        std::process::id()
    )));
    std::fs::create_dir(&root.0).unwrap();
    for directory in ["bin", "work", "cache"] {
        std::fs::create_dir_all(root.0.join(directory)).unwrap();
    }
    let executable = root.0.join("bin/remacs");
    std::fs::copy(env!("CARGO_BIN_EXE_remacs"), &executable).unwrap();
    let mut command = Command::new(executable);
    command
        .current_dir(root.0.join("work"))
        .env("TMPDIR", root.0.join("cache"))
        .env_remove("EMACSLOADPATH")
        .args(["-Q", "--batch", "--eval", &standalone_expression()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if no_elc {
        command.env("REMACS_NO_ELC", "1");
    } else {
        command.env_remove("REMACS_NO_ELC");
    }
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    // Interpreting Unicode normalization and the transitive dependencies of
    // semantic/ctxt and quail/emoji takes longer than loading compiled twins.
    let deadline = Instant::now() + Duration::from_secs(if no_elc { 600 } else { 90 });
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break (status, false);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            break (child.wait().unwrap(), true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = String::from_utf8(output.join().unwrap()).unwrap();
    let stderr = String::from_utf8_lossy(&errors.join().unwrap()).into_owned();
    let diagnostic = stderr
        .lines()
        .take(12)
        .chain(stderr.lines().rev().take(8))
        .map(|line| line.chars().take(300).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !timed_out,
        "standalone library load timed out (NO_ELC={no_elc}): {diagnostic}"
    );
    assert!(
        status.success(),
        "standalone library load failed (NO_ELC={no_elc}): {stdout}\n{diagnostic}"
    );
    assert_eq!(
        stdout,
        "((nil void-function (cl-loop return 1)) ((t t t) (t t t) (t t t) (t t t) (t t t)) (t standalone) t t t (1 2 3) nil nil nil (t user))",
        "{stderr}"
    );
}

#[test]
fn standalone_locate_paths_are_readable_and_loadable() {
    run_standalone(false);
}

#[test]
fn standalone_source_boot_locate_paths_are_readable_and_loadable() {
    run_standalone(true);
}

#[cfg(all(target_os = "macos", feature = "gui"))]
#[test]
fn relocated_app_reads_its_own_libraries_manuals_and_data() {
    let root = Sandbox(
        std::env::temp_dir().join(format!(
            "remacs-bundle-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )),
    );
    let profile = root.0.join("fast-dev");
    std::fs::create_dir_all(&profile).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_remacs"), profile.join("remacs")).unwrap();
    let packaged = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tools/package_macos_app.py"
        ))
        .env("CARGO_TARGET_DIR", &root.0)
        .output()
        .unwrap();
    assert!(
        packaged.status.success(),
        "{}",
        String::from_utf8_lossy(&packaged.stderr)
    );

    let relocated = root.0.join("資料").join("日本語 Remacs.app");
    std::fs::create_dir_all(relocated.parent().unwrap()).unwrap();
    std::fs::rename(profile.join("Remacs.app"), &relocated).unwrap();
    let resources = relocated.join("Contents/Resources").canonicalize().unwrap();
    assert_eq!(
        std::fs::read(resources.join("include/emacs-module.h")).unwrap().as_slice(),
        include_bytes!("../include/emacs-module.h"),
    );
    let output = Command::new(relocated.join("Contents/MacOS/remacs"))
        .current_dir(&root.0)
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &root.0)
        .env("REMACS_TEST_RESOURCES", resources)
        .env_remove("EMACSDATA")
        .env_remove("EMACSDOC")
        .env_remove("EMACSLOADPATH")
        .env_remove("INFOPATH")
        .args([
            "-Q",
            "--batch",
            "--eval",
            r#"(let* ((root (getenv "REMACS_TEST_RESOURCES"))
                 (etc (expand-file-name "etc/" root)))
              (require 'info)
              (load-theme 'wombat t)
              (prin1 (list
                (equal data-directory etc)
                (equal doc-directory etc)
                (equal (locate-library "simple") (expand-file-name "lisp/simple.el" root))
                (string-prefix-p
                 (concat "simple-" (substring (md5 "//simple.el") 0 8) "-")
                 (comp-el-to-eln-rel-filename (expand-file-name "lisp/simple.el" root)))
                (equal (symbol-file 'remacs--fill-no-space-between-p 'defun)
                       (expand-file-name "lisp/remacs-prelude.el" root))
                (equal (Info-find-file "emacs") (expand-file-name "info/emacs" root))
                (file-readable-p (expand-file-name "tutorials/TUTORIAL.ja" data-directory))
                (equal (documentation-property 'buffer-read-only 'variable-documentation t)
                       "Non-nil if this buffer is read-only.")
                (not (null (memq 'wombat custom-enabled-themes)))
                (equal charset-map-path (list (expand-file-name "charsets" etc))))))"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "(t t t t t t t t t t)");
}
