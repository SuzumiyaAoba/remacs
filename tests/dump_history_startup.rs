//! Definition provenance without a checkout, and after moving a saved image.
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = Self(std::env::temp_dir().join(format!(
            "remacs-history-{}-{nonce}-{name}",
            std::process::id()
        )));
        for name in ["bin", "work", "cache"] {
            std::fs::create_dir_all(fixture.0.join(name)).unwrap();
        }
        std::fs::copy(env!("CARGO_BIN_EXE_remacs"), fixture.0.join("bin/remacs")).unwrap();
        fixture
    }
    fn run(&self, args: &[&str], source: bool) -> String {
        self.run_at("bin/remacs", args, source)
    }
    fn run_at(&self, executable: &str, args: &[&str], source: bool) -> String {
        let mut command = Command::new(self.0.join(executable));
        command
            .current_dir(self.0.join("work"))
            .args(args)
            .env_remove("EMACSLOADPATH")
            .env("TMPDIR", self.0.join("cache"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if source {
            command.env("REMACS_NO_ELC", "1");
        } else {
            command.env_remove("REMACS_NO_ELC");
        }
        let mut child = command.spawn().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let out = std::thread::spawn(move || {
            let mut data = Vec::new();
            stdout.read_to_end(&mut data).unwrap();
            data
        });
        let err = std::thread::spawn(move || {
            let mut data = Vec::new();
            stderr.read_to_end(&mut data).unwrap();
            data
        });
        let deadline = Instant::now() + Duration::from_secs(120);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("startup history test timed out");
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let output = String::from_utf8(out.join().unwrap()).unwrap();
        let errors = String::from_utf8_lossy(&err.join().unwrap()).into_owned();
        assert!(status.success(), "{output}\n{errors}");
        output
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn copied_binary_exposes_readable_provenance_and_keeps_external_loads() {
    let fixture = Fixture::new("copied");
    let user = fixture.0.join("work/user-module.el");
    std::fs::write(&user, ";;; -*- lexical-binding: t; -*-\n(defun qa122-external () 122)\n(provide 'qa122-external)\n").unwrap();
    let cache = fixture.0.join("cache").to_string_lossy().into_owned();
    let user = user.to_string_lossy().into_owned();
    let program = format!(
        r#"(progn
      (dolist (entry load-history)
        (let ((file (car entry)))
          (when (stringp file)
            (unless (and (file-readable-p file) (string-prefix-p {cache:?} file))
              (error "Unusable dumped path %S" file)))))
      (require 'loadhist)
      (dolist (name '(cl-defgeneric macroexpand-all forward-paragraph))
        (unless (file-readable-p (symbol-file name 'defun)) (error "Missing provenance %S" name)))
      (let* ((vc-handled-backends nil) (location (find-function-noselect 'cl-defgeneric)))
        (unless (file-readable-p (buffer-file-name (car location))) (error "Unreadable definition")))
      (load {user:?} nil t)
      (unless (and (= (qa122-external) 122)
                   (equal (symbol-file 'qa122-external 'defun) {user:?})
                   (equal (feature-file 'qa122-external) {user:?}))
        (error "External provenance replaced"))
      (princ "ok"))"#
    );
    for source in [false, true] {
        assert_eq!(fixture.run(&["--batch", "--eval", &program], source), "ok");
    }
}

#[test]
fn image_moves_cached_provenance_without_changing_copied_strings() {
    let fixture = Fixture::new("cached-image");
    let image = fixture.0.join("history.pdmp").to_string_lossy().into_owned();
    let save = format!(
        r#"(progn
          (defvar qa122-cached-source (symbol-file 'cl-defgeneric 'defun))
          (defvar qa122-cached-literal (copy-sequence qa122-cached-source))
          (dump-emacs-portable {image:?})
          (princ "saved"))"#,
    );
    assert_eq!(fixture.run(&["--batch", "--eval", &save], false), "saved");
    let restore = r#"(let ((path (mapcar #'file-name-as-directory load-path)))
          (unless (and (eq qa122-cached-source (symbol-file 'cl-defgeneric 'defun))
                       (file-readable-p qa122-cached-source)
                       (file-readable-p qa122-cached-literal)
                       (not (equal qa122-cached-source qa122-cached-literal))
                       (member (file-name-directory qa122-cached-source) path)
                       (not (member (file-name-directory qa122-cached-literal) path)))
            (error "Incorrect cache relocation: %S %S"
                   qa122-cached-source qa122-cached-literal))
          (princ "restored"))"#;
    assert_eq!(
        fixture.run(&["--batch", "--dump-file", &image, "--eval", restore], false),
        "restored"
    );
}

#[test]
fn image_relocates_bundled_provenance_when_installed_sources_disappear() {
    let fixture = Fixture::new("image");
    let lisp = fixture.0.join("lisp");
    std::fs::create_dir(&lisp).unwrap();
    for name in ["simple.el", "cl-generic.el"] {
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("lisp")
                .join(name),
            lisp.join(name),
        )
        .unwrap();
    }
    let image = fixture
        .0
        .join("history.pdmp")
        .to_string_lossy()
        .into_owned();
    let stale = lisp.join("simple.el").to_string_lossy().into_owned();
    let save = format!(
        r#"(progn
      (defvar qa122-captured (symbol-file 'cl-defgeneric 'defun))
      (defvar qa122-literal (copy-sequence qa122-captured))
      (defvar qa122-path-index (make-hash-table :test 'equal))
      (puthash qa122-captured 'present qa122-path-index)
      (let ((current-load-list (list qa122-captured)))
        (fset 'qa122-redefined 'car) (defalias 'qa122-redefined 'cdr))
      (let ((vc-handled-backends nil))
        (find-file-noselect qa122-captured)
        (find-file-noselect {stale:?}))
      (set-file-times {stale:?} '(0 0))
      (dump-emacs-portable {image:?}) (princ "saved"))"#
    );
    assert_eq!(fixture.run(&["--batch", "--eval", &save], false), "saved");
    std::fs::remove_dir_all(lisp).unwrap();
    std::fs::remove_dir_all(fixture.0.join("cache")).unwrap();
    std::fs::create_dir(fixture.0.join("cache")).unwrap();
    let probe = r#"(progn
      (unless (and (file-readable-p qa122-captured)
                   (eq qa122-captured (symbol-file 'cl-defgeneric 'defun))
                   (eq qa122-captured (car (get 'qa122-redefined 'function-history)))
                   (eq (gethash qa122-captured qa122-path-index) 'present))
        (error "Source identity did not relocate: %S" qa122-captured))
      (when (or (equal qa122-literal qa122-captured) (file-exists-p qa122-literal))
        (error "Unrelated literal string was rewritten"))
      (unless (member (file-name-directory qa122-captured)
                      (mapcar #'file-name-as-directory load-path))
        (error "Source directory missing from load-path"))
      (dolist (entry load-history)
        (when (and (stringp (car entry)) (not (file-readable-p (car entry))))
          (error "Restored missing source %S" (car entry))))
      (with-current-buffer "cl-generic.el"
        (unless (and (file-readable-p buffer-file-name)
                     (file-directory-p default-directory)
                     (verify-visited-file-modtime (current-buffer)))
          (error "Source buffer did not relocate: %S in %S" buffer-file-name default-directory)))
      (with-current-buffer "simple.el"
        (when (verify-visited-file-modtime (current-buffer))
          (error "An external update before dumping was forgotten")))
      (princ "restored"))"#;
    assert_eq!(
        fixture.run(&["--batch", "--dump-file", &image, "--eval", probe], false),
        "restored"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn image_uses_the_current_app_bundle_even_when_the_old_bundle_exists() {
    let fixture = Fixture::new("relocated-app");
    let original = "Original.app/Contents/MacOS/remacs";
    let relocated = "資料/日本語 Remacs.app/Contents/MacOS/remacs";
    for (name, executable, contents) in [
        ("Original.app", original, "(setq qa-bundle-origin 'original)"),
        ("資料/日本語 Remacs.app", relocated, "(setq qa-bundle-origin 'relocated)"),
    ] {
        let executable = fixture.0.join(executable);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::copy(fixture.0.join("bin/remacs"), executable).unwrap();
        let lisp = fixture.0.join(name).join("Contents/Resources/lisp");
        std::fs::create_dir_all(&lisp).unwrap();
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lisp/cl-generic.el"),
            lisp.join("cl-generic.el"),
        )
        .unwrap();
        std::fs::write(lisp.join("qa-bundle-origin.el"), contents).unwrap();
        let info = fixture.0.join(name).join("Contents/Resources/info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(info.join("qa-bundle-manual.info"), contents).unwrap();
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("info/emacs.info"),
            info.join("emacs.info"),
        )
        .unwrap();
        std::fs::create_dir_all(fixture.0.join(name).join("Contents/Resources/etc/tutorials"))
            .unwrap();
    }
    let image = fixture.0.join("session.pdmp");
    let user_info = fixture.0.join("work/user-info");
    std::fs::create_dir(&user_info).unwrap();
    let user_info = format!("{}/", user_info.to_str().unwrap());
    let save = format!(
        "(progn (require 'cl-generic) (require 'info) (setenv \"INFOPATH\" nil) (info-initialize)
           (add-to-list 'Info-directory-list {user_info:?} t)
           (setq tutorial-directory (expand-file-name \"etc/tutorials/\" installation-directory))
           (with-current-buffer (get-buffer-create \"*QA Open Info*\")
             (Info-mode) (Info-find-node \"emacs\" \"Top\"))
           (dump-emacs-portable {:?}) (princ \"saved\"))",
        image.to_str().unwrap(),
    );
    let restore = format!(
        r#"(progn
          (load "qa-bundle-origin" nil t)
          (let ((root (expand-file-name "info/" installation-directory))
                (manual (Info-find-file "qa-bundle-manual")))
            (unless (and (string-prefix-p root manual)
                         (member {user_info:?} Info-directory-list)
                         (equal tutorial-directory
                                (expand-file-name "etc/tutorials/" installation-directory)))
              (error "Unexpected Info paths: %S, %S" manual Info-directory-list))
            (with-current-buffer "*QA Open Info*"
              (unless (and (equal Info-current-node "Top")
                           (string-prefix-p root Info-current-file))
                (error "Unexpected open Info node: %S, %S" Info-current-file Info-current-node))))
          (princ qa-bundle-origin))"#,
    );
    assert_eq!(
        fixture.run_at(original, &["-Q", "--batch", "--eval", &save], false),
        "saved",
    );
    assert_eq!(
        fixture.run_at(
            relocated,
            &[
                "-Q",
                "--batch",
                "--dump-file",
                image.to_str().unwrap(),
                "--eval",
                &restore,
            ],
            false,
        ),
        "relocated",
    );
}

#[test]
fn image_retains_an_installed_native_trampoline_after_cell_restoration() {
    let fixture = Fixture::new("native-trampoline");
    if fixture.run(&["--batch", "--eval", "(princ (native-comp-available-p))"], false) != "t" {
        return;
    }
    let image = fixture.0.join("trampoline.pdmp").to_string_lossy().into_owned();
    let output = fixture.0.join("restored.eln").to_string_lossy().into_owned();
    let save = format!(r#"(progn
      (let ((original (symbol-function 'symbol-value)))
        (fset 'symbol-value (lambda (_) 'replacement))
        (fset 'symbol-value original))
      (dump-emacs-portable {image:?}) (princ "saved"))"#);
    assert_eq!(fixture.run(&["--batch", "--eval", &save], false), "saved");
    let probe = format!(r#"(progn
      (require 'comp)
      (defvar qa-image-global 42)
      (let ((function (native-compile
                        (lambda () (setq quit-flag t inhibit-quit nil) qa-image-global)
                        {output:?}))
            (inhibit-quit t) (quit-flag nil))
        (let ((result (condition-case nil
                          (let ((inhibit-quit t)) (funcall function))
                        (quit 'caught))))
          (setq quit-flag nil)
          (prin1 result))))"#);
    assert_eq!(fixture.run(&["--batch", "--dump-file", &image, "--eval", &probe], false), "caught");
}
