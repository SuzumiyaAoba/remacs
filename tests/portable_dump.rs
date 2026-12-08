//! Portable images are exercised through separate copied executables, not
//! an in-process serializer round trip. Every fixture has independent paths.
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "remacs-pdump-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for directory in ["bin", "work", "producer-cache", "consumer-cache"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::copy(env!("CARGO_BIN_EXE_remacs"), root.join("bin/remacs")).unwrap();
        Self(root)
    }
    fn binary(&self) -> PathBuf {
        self.0.join("bin/remacs")
    }
    fn image(&self) -> PathBuf {
        self.0.join("work/image.pdmp")
    }
    fn command(&self, cache: &str) -> Command {
        let mut command = Command::new(self.binary());
        command
            .current_dir(self.0.join("work"))
            .env("TMPDIR", self.0.join(cache))
            .env_remove("EMACSLOADPATH")
            .env_remove("REMACS_NO_ELC")
            .args(["-Q", "--batch"]);
        command
    }
    fn eval(&self, cache: &str, args: &[&str], code: &str) -> Output {
        self.command(cache)
            .args(args)
            .args(["--eval", code])
            .output()
            .unwrap()
    }
    fn ok(output: Output) -> String {
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn literal(path: &Path) -> String {
    format!("{:?}", path.to_string_lossy())
}

#[test]
fn image_preserves_explicit_doc_directory_and_refreshes_the_startup_default() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let producer_docs = fixture.0.join("producer-docs");
    let consumer_docs = fixture.0.join("consumer-docs");
    let custom_docs = fixture.0.join("custom-docs");
    for directory in [&producer_docs, &consumer_docs, &custom_docs] {
        std::fs::create_dir(directory).unwrap();
    }
    std::fs::write(
        producer_docs.join("DOC"),
        b"\x1fFcar\nProducer function.\n\x1fVqa-restored-var\nProducer variable.\n",
    )
    .unwrap();
    std::fs::write(
        consumer_docs.join("DOC"),
        b"\x1fFcdr\nDifferent function.\n\x1fFcar\nConsumer function.\n\x1fVqa-restored-var\nConsumer variable.\n\x1fVqa-restored-user-doc\nStock variable.\n",
    )
    .unwrap();
    std::fs::write(custom_docs.join("ALT"), b"\x1fFcar\nSaved documentation.\n").unwrap();

    for explicit in [false, true] {
        let setup = if explicit {
            format!(
                r#"(setq doc-directory (file-name-as-directory {}))
                   (Snarf-documentation "ALT")"#,
                literal(&custom_docs)
            )
        } else {
            r#"(defvar qa-restored-var t)
               (defvar qa-restored-user-doc t "User documentation.")
               (Snarf-documentation "DOC")"#.to_owned()
        };
        let save = format!(
            r#"(progn {setup}
                 (add-hook 'after-pdump-load-hook
                           (lambda ()
                             (let ((documentation-dynamic-reload nil))
                               (setq restored-doc (documentation 'car t)
                                     restored-var (documentation-property
                                                   'qa-restored-var 'variable-documentation t)))))
                 (dump-emacs-portable {}))"#,
            literal(&image)
        );
        Fixture::ok(
            fixture
                .command("producer-cache")
                .env("EMACSDOC", &producer_docs)
                .args(["--eval", &save])
                .output()
                .unwrap(),
        );
        let expected = if explicit {
            &custom_docs
        } else {
            &consumer_docs
        };
        let assert_doc = format!(
            r#"(progn
                 (unless (equal doc-directory (file-name-as-directory {}))
                   (error "Unexpected DOC directory %s" doc-directory))
                 {})"#,
            literal(expected),
            if explicit {
                r#"(unless (equal restored-doc "Saved documentation.\n")
                      (error "Restored documentation was %S" restored-doc))"#
            } else {
                r#"(unless (equal (list restored-doc restored-var
                                        (documentation-property
                                         'qa-restored-user-doc 'variable-documentation t))
                                  '("Consumer function.\n" "Consumer variable.\n" "User documentation."))
                      (error "Restored DOC references differ: %S" (list restored-doc restored-var)))"#
            }
        );
        Fixture::ok(
            fixture
                .command("consumer-cache")
                .env("EMACSDOC", &consumer_docs)
                .args([
                    "--dump-file",
                    image.to_str().unwrap(),
                    "--eval",
                    &assert_doc,
                ])
                .output()
                .unwrap(),
        );
    }
}

#[test]
fn image_preserves_large_deletion_auto_save_protection() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let file = fixture.0.join("work/large-deletion.txt");
    std::fs::write(&file, "x".repeat(6000)).unwrap();
    let save = format!(
        r#"(progn
            (setq auto-save-list-file-name nil auto-save-file-name-transforms nil
                  auto-save-include-big-deletions nil)
            (find-file {})
            (auto-save-mode 1)
            (goto-char (point-max))
            (insert "!")
            (do-auto-save t t)
            (delete-region (point-min) (point-max))
            (insert "short")
            (do-auto-save nil t)
            (dump-emacs-portable {}))"#,
        literal(&file),
        literal(&image)
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &save));
    Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        r#"(let ((copy buffer-auto-save-file-name))
             (unless (equal (buffer-string) "short")
               (error "Deleted buffer content was not restored"))
             (do-auto-save t t)
             (unless (with-temp-buffer
                       (insert-file-contents copy)
                       (= (buffer-size) 6001))
               (error "Restore lost large-deletion protection"))
             (save-buffer)
             (goto-char (point-max))
             (insert "new edit")
             (do-auto-save t t)
             (unless (with-temp-buffer
                       (insert-file-contents copy)
                       (search-forward "new edit" nil t))
               (error "Normal saving did not re-enable auto-save")))"#,
    ));
}

#[test]
fn image_restores_signed_match_positions_before_startup_hooks() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let source = format!(
        r#"(progn
          (add-hook 'after-pdump-load-hook
                    (lambda () (setq qa-restored-match-data (match-data t))))
          (set-match-data '(2 -1))
          (dump-emacs-portable {} t))"#,
        literal(&image)
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &source));
    let restored = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        "(prin1 qa-restored-match-data)",
    ));
    assert_eq!(restored, "(2 -1)");
}

#[test]
fn image_preserves_window_configuration_identity_and_layout() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let source = format!(
        r#"(progn
          (split-window-below)
          (setq qa-layout (current-window-configuration)
                qa-layout-alias qa-layout
                qa-ordinary-record (record 'window-configuration))
          (delete-other-windows)
          (dump-emacs-portable {} t))"#,
        literal(&image)
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &source));
    let restored = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        r#"(prin1
             (list (window-configuration-p qa-layout)
                   (eq qa-layout qa-layout-alias)
                   (window-configuration-p qa-ordinary-record)
                   (set-window-configuration qa-layout)
                   (length (window-list))))"#,
    ));
    assert_eq!(restored, "(t t nil t 2)");
}

#[test]
fn image_preserves_registered_static_compositions() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let producer = format!(
        r#"(progn
          (require 'composite)
          (setq qa-pdump-composition (compose-string (copy-sequence "abc")))
          (setq qa-pdump-rule-composition
                (compose-string (copy-sequence "XY") nil nil (list ?X '(br . bl) ?Y)))
          (find-composition 0 nil qa-pdump-composition t)
          (find-composition 0 nil qa-pdump-rule-composition t)
          (dump-emacs-portable {} t))"#,
        literal(&image),
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let restored = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        r#"(let ((copy (compose-string (copy-sequence "abc"))))
          (find-composition 0 nil copy t)
          (prin1 (list (find-composition 1 nil qa-pdump-composition t)
                       (find-composition 0 nil qa-pdump-rule-composition t)
                       (eq (car (get-text-property 0 'composition copy))
                           (car (get-text-property 0 'composition qa-pdump-composition))))))"#,
    ));
    assert_eq!(restored, "((0 3 [97 98 99] t nil 1) (0 2 [88 (br . bl) 89] nil nil 2) t)");
}

#[test]
fn image_preserves_special_macro_cell_dispatch() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let source = format!("(dump-emacs-portable {} t)", literal(&image));
    Fixture::ok(fixture.eval("producer-cache", &[], &source));

    let default_macro = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        "(progn (defalias 'qa-pdump-defun-alias 'defun) \
         (condition-case err (eval '(qa-pdump-defun-alias)) \
           (wrong-number-of-arguments (prin1 err))))",
    ));
    assert_eq!(default_macro, "(wrong-number-of-arguments (2 . 2) 0)");

    let source = format!(
        "(progn \
           (fset 'defun (cons 'macro \
             (function (lambda (&rest args) '(quote redefined))))) \
           (dump-emacs-portable {} t))",
        literal(&image)
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &source));
    let replacement_macro = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        "(prin1 (eval '(defun qa-pdump-custom-defun nil 1)))",
    ));
    assert_eq!(replacement_macro, "redefined");
}

#[test]
fn image_preserves_copied_full_keymap_type_and_ascii_aliasing() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq keymap518-source (make-keymap)) \
         (define-key keymap518-source \"v\" (vector 97 98)) \
         (set-keymap-parent keymap518-source (make-sparse-keymap)) \
         (let ((child (make-sparse-keymap))) (define-key child \"x\" 'original) \
         (define-key keymap518-source \"p\" child)) \
         (setq keymap518-copy (copy-keymap keymap518-source)) \
         (use-global-map keymap518-copy) \
         (define-key keymap518-copy \"py\" 'extra) \
         (define-key keymap518-copy (vector (cons 65 90)) 'upper) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(let ((before (lookup-key keymap518-copy \"py\"))) \
         (define-key keymap518-copy (vector (cons 48 57)) 'digits) \
         (prin1 (list (char-table-p (cadr keymap518-copy)) before \
         (lookup-key keymap518-source \"py\") (lookup-key keymap518-copy \"py\") \
         (lookup-key keymap518-copy \"A\") (lookup-key keymap518-copy \"0\") \
         (eq (lookup-key keymap518-copy \"v\") (lookup-key keymap518-source \"v\")) \
         (eq (keymap-parent keymap518-copy) (keymap-parent keymap518-source)) \
         (eq (current-global-map) keymap518-copy) (eq global-map keymap518-copy))))",
    ));
    assert_eq!(result, "(t extra nil extra upper digits t t t nil)");
}

#[test]
fn image_preserves_interpreted_closure_body_identity_and_mutations() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq closure-body-source (list 42) \
         closure-body-function \
         (make-interpreted-closure nil closure-body-source nil) \
         closure-root-function (eval '(function (lambda (x) x)) t)) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (eq (aref closure-body-function 1) closure-body-source) \
         (funcall closure-body-function) \
         (progn (setcar closure-body-source 7) (funcall closure-body-function)) \
         (eq (aref closure-root-function 2) (aref (eval '(function (lambda () 1)) t) 2))))",
    ));
    assert_eq!(result, "(t 42 7 t)");
}

#[test]
fn image_preserves_overlay_opacity_for_sequence_operations() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (with-current-buffer (get-buffer-create \"overlay484\") \
         (insert \"abc\") (setq overlay484-live (make-overlay 1 3)) \
         (overlay-put overlay484-live 'tag 'value) \
         (setq overlay484-dead (copy-overlay overlay484-live)) (delete-overlay overlay484-dead) \
         (delete-overlay overlay484-live)) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (overlayp overlay484-live) (vectorp overlay484-live) \
         (arrayp overlay484-live) (sequencep overlay484-live) \
         (eq (copy-tree overlay484-live t) overlay484-live) (vectorp overlay484-dead) \
         (overlay-get overlay484-live 'tag) \
         (condition-case e (length overlay484-live) (error (cadr e))) \
         (condition-case e (aref overlay484-live 0) (error (cadr e)))))",
    ));
    assert_eq!(result, "(t nil nil nil t nil value sequencep arrayp)");
}

#[test]
fn image_preserves_font_and_obarray_kinds_without_confusing_record_tags() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq tags477-font (font-spec :family \"Monospace\") \
         tags477-table (obarray-make) \
         tags477-records (list (record 'font-spec (list 'payload)) (record 'obarray [] 3))) \
         (intern \"saved-key\" tags477-table) \
         (setq tags479-a (obarray-make) tags479-b (obarray-make) \
         tags479-keys (make-hash-table :test 'equal)) \
         (puthash tags479-a 'first tags479-keys) (puthash tags479-b 'second tags479-keys) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (fontp tags477-font) (recordp tags477-font) \
         (font-get tags477-font :family) (obarrayp tags477-table) \
         (symbol-name (intern-soft \"saved-key\" tags477-table)) \
         (mapcar #'recordp tags477-records) \
         (mapcar (lambda (r) (eq r (copy-tree r t))) tags477-records) \
         (hash-table-count tags479-keys) (gethash tags479-a tags479-keys) \
         (gethash tags479-b tags479-keys) (gethash (obarray-make) tags479-keys 'missing)))",
    ));
    assert_eq!(result, "(t nil Monospace t \"saved-key\" (t t) (nil nil) 2 first second missing)");
}

#[test]
fn image_preserves_opaque_vector_kinds_and_ordinary_records_with_matching_tags() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq kinds469-bits (bool-vector t nil) \
         kinds469-table (make-char-table 'test) \
         kinds469-record-bits (record 'bool-vector [1 0]) \
         kinds469-record-table (record 'char-table 'test (make-vector 65 nil))) \
         (aset kinds469-table 65 'cell) (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(let ((values (list kinds469-bits kinds469-table kinds469-record-bits kinds469-record-table))) \
         (prin1 (list (mapcar #'recordp values) (mapcar #'bool-vector-p values) \
         (mapcar #'char-table-p values) (aref kinds469-bits 0) (aref kinds469-table 65))))",
    ));
    assert_eq!(result, "((nil nil t t) (t nil nil nil) (nil t nil nil) t cell)");
}

#[test]
fn image_preserves_sub_char_table_kind_distinct_from_a_record_tag() {
    let fixture = Fixture::new();
    let source = format!("#^^[3 0{}]", " nil".repeat(128));
    let producer = format!(
        "(progn (setq kinds469-sub-char-table (read {:?}) \
         kinds469-fake-sub-char-table (record 'sub-char-table 1 0 nil)) \
         (dump-emacs-portable {} t))",
        source,
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (prin1-to-string kinds469-sub-char-table) \
         (prin1-to-string kinds469-fake-sub-char-table)))",
    ));
    assert_eq!(
        result,
        format!("({:?} {:?})", source, "#s(sub-char-table 1 0 nil)")
    );
}

#[test]
fn image_preserves_distinct_raw_byte_string_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq bytes400-table (make-hash-table :test 'equal)) \
         (puthash (unibyte-string 255) 'unibyte bytes400-table) \
         (puthash (string #x3fffff) 'multibyte bytes400-table) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (hash-table-count bytes400-table) \
         (gethash (unibyte-string 255) bytes400-table) \
         (gethash (string #x3fffff) bytes400-table)))",
    ));
    assert_eq!(result, "(2 unibyte multibyte)");
}

#[test]
fn image_preserves_the_global_empty_vector_identity_and_eq_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq empty368-vector (vector) empty368-table (make-hash-table :test 'eq) \
         empty368-obarray (obarray-make)) \
         (puthash empty368-vector 'found empty368-table) (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(progn (intern \"new-after-restore\" empty368-obarray) \
         (prin1 (list (eq empty368-vector (vector)) (eq empty368-vector []) \
         (gethash [] empty368-table) (length []))))",
    ));
    assert_eq!(result, "(t t found 0)");
}

#[test]
fn image_restores_shared_lisp_state_buffers_and_reports_actual_startup() {
    let fixture = Fixture::new();
    let code = format!(
        r#"(progn
      (setq dump112-cycle (list 'payload)) (setcdr dump112-cycle dump112-cycle)
      (setq dump112-alias dump112-cycle)
      (setq dump112-shared (eval '(let ((n 6)) (list (lambda () (setq n (1+ n))) (lambda () n))) t))
      (defun dump112-function (arg) (+ arg 5))
      (defalias 'dump112-function-alias 'dump112-function)
      (advice-add 'dump112-function :filter-return (lambda (value) (* value 2)))
      (setq dump112-float 1.25 dump112-hash (make-hash-table :test 'eq))
      (puthash dump112-float dump112-cycle dump112-hash)
      (setq dump112-symbol (make-symbol "dump112-name"))
      (setq dump124-name (propertize (string-to-multibyte "dump124-name") 'dump124-tag 124))
      (setq dump124-symbol (make-symbol dump124-name))
      (setq dump112-obarray (obarray-make))
      (setq dump112-other-symbol (intern "dump112-only-custom" dump112-obarray))
      (setq dump-byte-name (concat "dump-byte-key-" (unibyte-string 255))
            dump-multi-name (concat "dump-byte-key-" (string #x3fffff))
            dump-byte-symbol (intern dump-byte-name)
            dump-multi-symbol (intern dump-multi-name))
      (setq dump-mutated-symbol (intern (copy-sequence "dump-mutated-name-x")))
      (aset (symbol-name dump-mutated-symbol) 18 ?y)
      (setq dump-original-name-symbol (intern "dump-mutated-name-x"))
      (string #x110005) (setq dump112-mule (string #x110007 #x110001))
      (setq dump112-bytes (unibyte-string 0 127 128 255))
      (setq dump112-buffer (get-buffer-create "dump112-buffer"))
      (with-current-buffer dump112-buffer
        (insert "日本語 abc") (put-text-property 1 3 'dump-property dump112-cycle)
        (narrow-to-region 2 7) (goto-char 4)
        (set (make-local-variable 'dump-local) dump112-cycle))
      (setq dump112-indirect (make-indirect-buffer dump112-buffer "dump112-indirect"))
      (setq dump114-unibyte (get-buffer-create "dump114-unibyte"))
      (with-current-buffer dump114-unibyte
        (set-buffer-multibyte nil) (insert (unibyte-string 128 255)))
      (setq dump112-marker (with-current-buffer dump112-buffer (copy-marker 4)))
      (setq dump112-overlay (with-current-buffer dump112-buffer (make-overlay 2 3)))
      (overlay-put dump112-overlay 'dump-property dump112-cycle) (delete-overlay dump112-overlay)
      (setq dump128-overlay (with-current-buffer dump112-buffer (make-overlay 2 3)))
      (overlay-put dump128-overlay 'dump-property dump112-cycle) (delete-overlay dump128-overlay)
      (setq dump128-index (make-hash-table :test 'equal))
      (puthash dump112-overlay 'overlay-value dump128-index)
      (let ((source (generate-new-buffer " *dump307-source*")))
        (with-current-buffer source (insert "abcd"))
        (setq dump307-killed (make-overlay 1 3 source t t))
        (overlay-put dump307-killed 'dump-property dump112-cycle)
        (kill-buffer source))
      (setq after-pdump-load-hook (list (lambda () (setq dump112-hook-ran t))))
      (let ((original (symbol-function 'format)) (active nil))
        (unwind-protect
            (progn
              (fset 'format (lambda (&rest args)
                              (when active
                                (setq dump-gensym-format (car args) dump-gensym-prefix (cadr args)))
                              (apply original args)))
              (setq active t) (gensym))
          (setq active nil) (fset 'format original)))
      (aset dump-gensym-prefix 0 ?p)
      (dump-emacs-portable {} t)
      (prin1 (list (pdumper-stats) (> (file-attribute-size (file-attributes {})) 100))))"#,
        literal(&fixture.image()),
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &code)),
        "(nil t)"
    );
    std::fs::remove_dir_all(fixture.0.join("producer-cache")).unwrap();
    let code = format!(
        r#"(progn
      (require 'avl-tree)
      (let ((stats (pdumper-stats)))
        (prin1 (list
          (eq dump112-cycle dump112-alias)
          (eq dump112-cycle (cdr dump112-cycle))
          (= (dump112-function-alias 3) 16)
          (= (funcall (car dump112-shared)) 7) (= (funcall (cadr dump112-shared)) 7)
          (eq (gethash dump112-float dump112-hash) dump112-cycle)
          (not (intern-soft (symbol-name dump112-symbol)))
          (eq dump124-name (symbol-name dump124-symbol))
          (= (get-text-property 0 'dump124-tag (symbol-name dump124-symbol)) 124)
          (multibyte-string-p (symbol-name dump124-symbol))
          (progn (put-text-property 0 1 'dump124-later t dump124-name)
                 (get-text-property 0 'dump124-later (symbol-name dump124-symbol)))
          (eq (intern-soft "dump112-only-custom" dump112-obarray) dump112-other-symbol)
          (not (intern-soft "dump112-only-custom"))
          (not (eq dump-byte-symbol dump-multi-symbol))
          (eq dump-byte-symbol (intern dump-byte-name))
          (eq dump-multi-symbol (intern dump-multi-name))
          (eq dump-byte-name (symbol-name dump-byte-symbol))
          (eq dump-multi-name (symbol-name dump-multi-symbol))
          (not (eq dump-mutated-symbol dump-original-name-symbol))
          (eq (intern "dump-mutated-name-x") dump-original-name-symbol)
          (let ((original (symbol-function 'format)) (active nil) identity (gensym-counter 200))
            (unwind-protect
                (progn
                  (fset 'format (lambda (&rest args)
                                  (when active
                                    (setq identity (list (eq (car args) dump-gensym-format)
                                                         (eq (cadr args) dump-gensym-prefix))))
                                  (apply original args)))
                  (setq active t)
                  (and (equal (symbol-name (gensym)) "p200") (equal identity '(t t))))
              (setq active nil) (fset 'format original)))
          (equal (string-to-list dump112-mule) '(1114119 1114113))
          (not (multibyte-string-p dump112-bytes)) (= (aref dump112-bytes 2) 128) (= (aref dump112-bytes 3) 255)
          (and (with-current-buffer dump112-buffer
            (and (= (point) 4) (= (point-min) 2) (= (point-max) 7)
                 (= (gap-position) 8) (= (gap-size) 7)
                 (eq dump-local dump112-cycle) (eq (get-text-property 2 'dump-property) dump112-cycle)))
               (with-current-buffer dump114-unibyte
                 (and (not enable-multibyte-characters) (= (gap-position) 3) (= (gap-size) 18))))
          (eq (buffer-base-buffer dump112-indirect) dump112-buffer)
          (eq (marker-buffer dump112-marker) dump112-buffer) (= (marker-position dump112-marker) 4)
          (overlayp dump112-overlay) (not (overlay-buffer dump112-overlay))
          (eq (overlay-get dump112-overlay 'dump-property) dump112-cycle)
          (equal dump112-overlay dump128-overlay)
          (eq (gethash dump128-overlay dump128-index) 'overlay-value)
          (overlayp dump307-killed) (not (overlay-buffer dump307-killed))
          (eq (overlay-get dump307-killed 'dump-property) dump112-cycle)
          (with-temp-buffer
            (insert "abcd") (move-overlay dump307-killed 2 4)
            (and (eq (overlay-buffer dump307-killed) (current-buffer))
                 (= (overlay-start dump307-killed) 2)
                 (= (overlay-end dump307-killed) 4)
                 (eq (overlay-get dump307-killed 'dump-property) dump112-cycle)))
          dump112-hook-ran
          (eq (cdr (assq 'dumped-with-pdumper stats)) t)
          (floatp (cdr (assq 'load-time stats))) (> (cdr (assq 'load-time stats)) 0)
          (equal (cdr (assq 'dump-file-name stats)) {})
          (not (member "--dump-file" command-line-args))
          (let ((path (locate-library "avl-tree")))
            (and (file-readable-p path)
                 (member (directory-file-name (file-name-directory path))
                         (mapcar #'directory-file-name load-path)) t))))))"#,
        literal(&fixture.image())
    );
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        &code,
    ));
    assert_eq!(result, format!("({})", vec!["t"; 45].join(" ")));
    let equals = format!("--dump-file={}", fixture.image().display());
    assert_eq!(
        Fixture::ok(fixture.eval(
            "consumer-cache",
            &[&equals],
            "(prin1 (list (dump112-function 3) (cdr (assq 'dumped-with-pdumper (pdumper-stats)))))"
        )),
        "(16 t)"
    );
    let sidecar = fixture.binary().with_extension("pdmp");
    std::fs::copy(fixture.image(), &sidecar).unwrap();
    let code = format!(
        "(prin1 (list (dump112-function 3) (equal (cdr (assq 'dump-file-name (pdumper-stats))) {})))",
        literal(&sidecar)
    );
    assert_eq!(
        Fixture::ok(fixture.eval("consumer-cache", &[], &code)),
        "(16 t)"
    );
}

#[cfg(unix)]
#[test]
fn restored_process_search_and_shell_use_the_new_environment() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let image = fixture.image();
    for role in ["producer", "consumer"] {
        let dir = fixture.0.join(role);
        std::fs::create_dir(&dir).unwrap();
        let helper = dir.join("qa-dump-command");
        std::fs::write(&helper, format!("#!/bin/sh\nprintf '%s' '{role}'\n")).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let start = |role: &str, shell: &str| {
        let mut command = Command::new(fixture.binary());
        command
            .current_dir(fixture.0.join("work"))
            .env("TMPDIR", fixture.0.join(format!("{role}-cache")))
            .env_remove("EMACSLOADPATH")
            .env_remove("REMACS_NO_ELC")
            .env("PATH", fixture.0.join(role).as_os_str())
            .env("EMACSPATH", fixture.0.join(role).as_os_str())
            .env("SHELL", shell)
            .args(["-Q", "--batch"]);
        command
    };
    let producer = format!(
        r#"(progn
             (add-hook 'after-pdump-load-hook
                       (lambda () (setq qa-saved-lookup
                                        (list (car exec-path) shell-file-name
                                              (directory-file-name exec-directory)))))
             (dump-emacs-portable {}))"#,
        literal(&image)
    );
    Fixture::ok(
        start("producer", "/bin/sh")
            .args(["--eval", &producer])
            .output()
            .unwrap(),
    );
    let consumer = r#"(prin1
        (list (mapcar #'file-name-nondirectory qa-saved-lookup)
              (with-temp-buffer
                (call-process "qa-dump-command" nil t)
                (buffer-string))))"#;
    let output = start("consumer", "/bin/zsh")
        .arg("--dump-file")
        .arg(&image)
        .args(["--eval", consumer])
        .output()
        .unwrap();
    assert_eq!(
        Fixture::ok(output),
        r#"(("consumer" "zsh" "consumer") "consumer")"#
    );
}

#[test]
fn restored_command_line_uses_the_new_working_directory() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let source = fixture.0.join("work");
    let target = fixture.0.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(source.join("relative.txt"), "saved directory").unwrap();
    std::fs::write(target.join("relative.txt"), "new directory").unwrap();
    let producer = format!(
        r#"(let ((directory default-directory))
             (with-current-buffer (get-buffer-create "image-local-dir")
               (setq-local default-directory directory))
             (setq-local default-directory directory)
             (add-hook 'after-pdump-load-hook
                       (lambda ()
                         (setq qa-startup-dirs
                               (list default-directory command-line-default-directory))))
             (dump-emacs-portable {}))"#,
        literal(&image)
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));

    let output = Command::new(fixture.binary())
        .current_dir(&target)
        .env("TMPDIR", fixture.0.join("consumer-cache"))
        .args(["-Q", "--batch", "--dump-file"])
        .arg(&image)
        .arg("relative.txt")
        .args([
            "--eval",
            r#"(prin1 (list (buffer-string)
                            (mapcar (lambda (dir)
                                      (file-name-nondirectory (directory-file-name dir)))
                                    qa-startup-dirs)
                            (file-name-nondirectory
                             (directory-file-name command-line-default-directory))
                            (with-current-buffer "image-local-dir"
                              (file-name-nondirectory (directory-file-name default-directory)))))"#,
        ])
        .output()
        .unwrap();
    assert_eq!(
        Fixture::ok(output),
        r#"("new directory" ("target" "work") "target" "work")"#
    );
}

#[test]
fn lisp_fingerprint_starts_with_executable_identity_and_restores_lisp_overrides() {
    let fixture = Fixture::new();
    let image = fixture.image();
    let digest = Fixture::ok(
        Command::new(fixture.binary())
            .arg("--fingerprint")
            .output()
            .unwrap(),
    );
    let default_value = format!("({:?} nil t)", digest.trim_end());
    let producer = format!(
        r#"(progn
          (prin1 (list pdumper-fingerprint (multibyte-string-p pdumper-fingerprint)
                       (special-variable-p 'pdumper-fingerprint)))
          (setq pdumper-fingerprint "user override")
          (add-hook 'after-pdump-load-hook
                    (lambda () (setq qa-startup-fingerprint pdumper-fingerprint)))
          (dump-emacs-portable {}))"#,
        literal(&image)
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        default_value
    );
    let restored = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", image.to_str().unwrap()],
        "(prin1 (list pdumper-fingerprint qa-startup-fingerprint))",
    ));
    assert_eq!(restored, r#"("user override" "user override")"#);
}

#[test]
fn invalid_images_fail_before_command_execution() {
    let fixture = Fixture::new();
    let code = format!("(dump-emacs-portable {})", literal(&fixture.image()));
    Fixture::ok(fixture.eval("producer-cache", &[], &code));
    let bytes = std::fs::read(fixture.image()).unwrap();
    let fingerprint = Fixture::ok(
        Command::new(fixture.binary())
            .arg("--fingerprint")
            .output()
            .unwrap(),
    );
    let magic = b"REMACS-PDMP\0V1\n";
    let header_hex: String = bytes[magic.len()..magic.len() + 32]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(fingerprint, format!("{header_hex}\n"));
    for case in ["magic", "fingerprint", "checksum", "truncated"] {
        let path = fixture.0.join(format!("{case}.pdmp"));
        let mut data = bytes.clone();
        match case {
            "magic" => data[0] ^= 1,
            "fingerprint" => data[16] ^= 1,
            "checksum" => {
                let last = data.len() - 1;
                data[last] ^= 1;
            }
            _ => {
                data.truncate(data.len() - 7);
            }
        }
        std::fs::write(&path, data).unwrap();
        let output = fixture.eval(
            "consumer-cache",
            &["--dump-file", path.to_str().unwrap()],
            "(princ \"COMMAND-RAN\")",
        );
        assert!(!output.status.success(), "accepted {case}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("COMMAND-RAN"));
    }
}

#[test]
fn image_restores_arbitrary_integers_and_identity_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq dump2-number (expt 2 130) dump2-alias dump2-number \
                       dump2-distinct (expt 2 130) dump2-index (make-hash-table :test 'eq)) \
                (puthash dump2-number 'saved dump2-index) \
                (dump-emacs-portable {} t) (princ \"created\"))",
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        "created"
    );
    let consumer = "(prin1 (list (integerp dump2-number) (bignump dump2-number) \
                            (eq dump2-number dump2-alias) (eq dump2-number dump2-distinct) \
                            (eql dump2-number dump2-distinct) \
                            (gethash dump2-number dump2-index) (gethash dump2-distinct dump2-index) \
                            (number-to-string (1+ dump2-number))))";
    assert_eq!(
        Fixture::ok(fixture.eval(
            "consumer-cache",
            &["--dump-file", fixture.image().to_str().unwrap()],
            consumer
        )),
        r#"(t t t nil t saved nil "1361129467683753853853498429727072845825")"#
    );
}

#[test]
fn image_restores_equal_hash_keys_for_distinct_obarrays() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq dump479-left (obarray-make) dump479-right (obarray-make) \
                      dump479-table (make-hash-table :test 'equal)) \
                (puthash dump479-left 'left dump479-table) \
                (puthash dump479-right 'right dump479-table) \
                (dump-emacs-portable {} t) (princ \"created\"))",
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        "created"
    );
    let restored = fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(prin1 (list (equal dump479-left dump479-right)\
                      (hash-table-count dump479-table)\
                      (gethash dump479-left dump479-table)\
                      (gethash dump479-right dump479-table)))",
    );
    assert_eq!(Fixture::ok(restored), "(nil 2 left right)");
}

#[test]
fn image_restores_autosave_counters_for_base_and_indirect_buffers() {
    let fixture = Fixture::new();
    let producer = format!(
        r#"(progn
          (setq dump155-base (get-buffer-create "dump155-base"))
          (with-current-buffer dump155-base
            (insert "x") (restore-buffer-modified-p 'autosaved))
          (setq dump155-indirect (make-indirect-buffer dump155-base "dump155-indirect"))
          (dump-emacs-portable {} t)
          (prin1 (list (buffer-modified-p dump155-base)
                       (buffer-modified-p dump155-indirect))))"#,
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        "(autosaved t)"
    );
    std::fs::remove_dir_all(fixture.0.join("producer-cache")).unwrap();
    let consumer = r#"(prin1 (list
        (buffer-modified-p dump155-base)
        (buffer-modified-p dump155-indirect)
        (with-current-buffer dump155-indirect
          (insert "y")
          (list (buffer-modified-p dump155-base)
                (buffer-modified-p dump155-indirect)))))"#;
    assert_eq!(
        Fixture::ok(fixture.eval(
            "consumer-cache",
            &["--dump-file", fixture.image().to_str().unwrap()],
            consumer
        )),
        "(autosaved t (t t))"
    );
}

#[test]
fn restored_weak_tables_keep_live_keys_and_release_unreachable_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        r#"(progn
          (setq dump194-table (make-hash-table :test 'eq :weakness 'key))
          (setq dump194-keep (vector 'keep))
          (puthash dump194-keep 'retained dump194-table)
          (dotimes (n 1000) (puthash (vector n) n dump194-table))
          (dump-emacs-portable {} t) (prin1 'ready))"#,
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        "ready"
    );
    std::fs::remove_dir_all(fixture.0.join("producer-cache")).unwrap();
    let consumer = "(let ((capacity (hash-table-size dump194-table))) \
        (garbage-collect) (garbage-collect) \
        (prin1 (list capacity (hash-table-size dump194-table) \
          (hash-table-count dump194-table) (gethash dump194-keep dump194-table))))";
    assert_eq!(
        Fixture::ok(fixture.eval(
            "consumer-cache",
            &["--dump-file", fixture.image().to_str().unwrap()],
            consumer
        )),
        "(1536 1536 1 retained)"
    );
}

#[test]
fn image_restores_recursive_mutex_ownership() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq dump196-mutex (make-mutex \"recursive\")) \
          (mutex-lock dump196-mutex) (mutex-lock dump196-mutex) \
          (dump-emacs-portable {} t) (princ \"ready\"))",
        literal(&fixture.image())
    );
    assert_eq!(
        Fixture::ok(fixture.eval("producer-cache", &[], &producer)),
        "ready"
    );
    let consumer = "(progn (mutex-unlock dump196-mutex) \
        (let ((worker (make-thread (lambda () (with-mutex dump196-mutex 42))))) \
          (thread-yield) \
          (let ((blocked (eq (thread--blocker worker) dump196-mutex))) \
            (mutex-unlock dump196-mutex) (prin1 (list blocked (thread-join worker))))))";
    assert_eq!(
        Fixture::ok(fixture.eval(
            "consumer-cache",
            &["--dump-file", fixture.image().to_str().unwrap()],
            consumer
        )),
        "(t 42)"
    );
}

#[test]
fn image_preserves_shared_empty_string_kinds_and_eq_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq empty552-u (make-string 0 65) empty552-m (make-string 0 65 t) \
         empty552-table (make-hash-table :test 'eq)) \
         (puthash empty552-u 'unibyte empty552-table) \
         (puthash empty552-m 'multibyte empty552-table) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(progn (garbage-collect) \
         (prin1 (list (eq empty552-u (make-string 0 65)) \
         (eq empty552-m (make-string 0 65 t)) (eq empty552-u empty552-m) \
         (gethash (make-string 0 65) empty552-table) \
         (gethash (make-string 0 65 t) empty552-table) \
         (multibyte-string-p empty552-u) (multibyte-string-p empty552-m))))",
    ));
    assert_eq!(result, "(t t nil unibyte multibyte nil t)");
}

#[test]
fn image_restores_positioned_symbol_kinds_views_and_hash_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn (setq symbols-with-pos-enabled nil dump571-value 18 \
         dump571-p (position-symbol 'dump571-value 9) \
         dump571-nil (position-symbol nil 7) \
         dump571-fake (record 'symbol-with-pos 'dump571-value 9) \
         dump571-hash (make-hash-table :test 'eq) \
         dump571-equal (make-hash-table :test 'equal) \
         dump571-nils (make-hash-table :test 'eq)) \
         (setq symbols-with-pos-enabled t) \
         (puthash dump571-p 'found dump571-hash) \
         (puthash (list dump571-p) 'nested dump571-equal) \
         (puthash dump571-nil 'nil-found dump571-nils) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(progn (garbage-collect) (prin1 (list \
         symbols-with-pos-enabled (type-of dump571-p) (symbolp dump571-p) \
         (symbol-with-pos-pos dump571-p) (eq dump571-p 'dump571-value) \
         (gethash 'dump571-value dump571-hash) \
         (gethash (list 'dump571-value) dump571-equal) \
         (gethash nil dump571-nils) (eq (bare-symbol dump571-nil) nil) \
         (recordp dump571-fake) (symbol-with-pos-p dump571-fake) \
         (let ((symbols-with-pos-enabled nil)) \
          (list (type-of dump571-p) (symbolp dump571-p) \
                (eq dump571-p 'dump571-value)))))))",
    ));
    assert_eq!(result, "(t symbol t 9 t found nested nil-found t t nil (symbol-with-pos nil nil))");
}

#[test]
fn image_preserves_wide_characters_in_names_buffers_and_hash_keys() {
    let fixture = Fixture::new();
    let producer = format!(
        "(progn \
         (setq dump624-text (string #xf0080 #x3fff80 #xd800 #xf0100 #x110000 #x200000)) \
         (setq dump624-name (concat \"wide-name-\" dump624-text)) \
         (setq dump624-symbol (intern dump624-name)) \
         (set dump624-symbol dump624-text) \
         (setq dump624-hash (make-hash-table :test 'equal)) \
         (puthash dump624-text 'preserved dump624-hash) \
         (setq dump624-buffer (get-buffer-create (concat \"wide-buffer-\" dump624-text))) \
         (with-current-buffer dump624-buffer (insert dump624-text)) \
         (dump-emacs-portable {} t))",
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        "(progn (garbage-collect) \
         (let ((codes '(983168 4194176 55296 983296 1114112 2097152))) \
          (prin1 (list \
           (equal (string-to-list dump624-text) codes) \
           (eq (symbol-name dump624-symbol) dump624-name) \
           (eq (intern dump624-name) dump624-symbol) \
           (eq (symbol-value dump624-symbol) dump624-text) \
           (gethash (apply #'string codes) dump624-hash) \
           (with-current-buffer dump624-buffer \
            (equal (string-to-list (buffer-string)) codes))))))",
    ));
    assert_eq!(result, "(t t t t preserved t)");
}

#[test]
fn image_restores_face_symbol_identity_and_default_layers() {
    let fixture = Fixture::new();
    let producer = format!(
        r#"(progn
          (setq dump674-wide (intern (concat "image-face-" (string #x1a0000))))
          (setq dump674-literal (intern (concat "image-face-" (string 92) "x{{1a0000}}")))
          (setq dump674-first (make-symbol "image-uninterned-face"))
          (setq dump674-second (make-symbol "image-uninterned-face"))
          (setq dump674-byte (intern (concat "image-byte-face-" (unibyte-string 128))))
          (setq dump674-unicode (intern (concat "image-byte-face-" (string 128))))
          (setq dump674-name (symbol-name dump674-wide))
          (dolist (pair (list (cons dump674-wide "red") (cons dump674-literal "blue")
                             (cons dump674-first "red") (cons dump674-second "blue")
                             (cons dump674-byte "red") (cons dump674-unicode "blue")))
            (make-face (car pair))
            (set-face-attribute (car pair) nil :foreground (cdr pair)))
          (set-face-attribute dump674-wide t :background "green")
          (set-face-attribute dump674-literal t :background "yellow")
          (setq dump674-alias (make-symbol "image-face-alias"))
          (put dump674-alias 'face-alias dump674-wide)
          (dump-emacs-portable {} t))"#,
        literal(&fixture.image())
    );
    Fixture::ok(fixture.eval("producer-cache", &[], &producer));
    let result = Fixture::ok(fixture.eval(
        "consumer-cache",
        &["--dump-file", fixture.image().to_str().unwrap()],
        r#"(progn (garbage-collect)
          (prin1 (list
            (face-attribute dump674-wide :foreground nil t)
            (face-attribute dump674-literal :foreground nil t)
            (face-attribute dump674-first :foreground nil t)
            (face-attribute dump674-second :foreground nil t)
            (face-attribute dump674-byte :foreground nil t)
            (face-attribute dump674-unicode :foreground nil t)
            (face-attribute dump674-wide :background t)
            (face-attribute dump674-literal :background t)
            (face-attribute dump674-alias :foreground nil t)
            (eq (face-name dump674-wide) dump674-name)
            (eq dump674-first dump674-second))))"#,
    ));
    assert_eq!(
        result,
        r#"("red" "blue" "red" "blue" "red" "blue" "green" "yellow" "red" t nil)"#
    );
}
