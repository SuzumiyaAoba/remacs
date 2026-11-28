//! Load independently compiled modules via GNU's public C ABI and normal Lisp entry points.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(executable: &Path, directory: &Path, option: Option<&str>) -> Vec<u8> {
    let mut command = Command::new(executable);
    command
        .current_dir(directory)
        .env("REMACS_TEST_MODULE_DIR", directory)
        .args(["-Q", "--batch"]);
    if let Some(option) = option {
        command.arg(option).args(["--eval", "(when (or buffer-file-name (member \"--module-assertions\" command-line-args)) (error \"Unconsumed startup option\"))"]);
    }
    let output = command
        .args([
            "-l",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/modules/abi.el"),
        ])
        .output()
        .expect("start editor");
    assert!(
        output.status.success(),
        "{}: {}\n{}",
        executable.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn check_global_reference_diagnostic(executable: &Path, directory: &Path) {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let mut command = Command::new(executable);
    command.current_dir(directory).args([
        "-Q",
        "--batch",
        "-module-assertions",
        "--eval",
        "(module-load (expand-file-name \"reference-category.so\"))",
    ]);
    // The check terminates this child with SIGABRT. A core image is not part
    // of the fixture and can be much larger than the compiled modules.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let output = command
        .output()
        .expect("start editor with module assertions");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{stderr}");
    assert!(output.stdout.starts_with(b"checking global references"));
    assert!(
        stderr.lines().any(|line| line
            == "Emacs module assertion: Global value was not found in list of 1 globals"),
        "{stderr}"
    );
}

#[test]
fn gnu_module_abi_and_lisp_dispatch() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture =
        Fixture(std::env::temp_dir().join(format!("remacs-module-{}-{nonce}", std::process::id())));
    let directory = fixture.0.join("モジュール");
    std::fs::create_dir_all(&directory).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // The plain Lisp source deliberately competes with a module of the same name.
    std::fs::write(
        directory.join("qa-native.el"),
        ";;; -*- lexical-binding: t; -*-\n(setq qa-module-source-override 'source)\n",
    )
    .unwrap();
    for (name, flag) in [
        ("qa-native", None),
        ("nongpl", Some("-DNO_GPL_MARKER")),
        ("noinit", Some("-DNO_INITIALIZER")),
        ("badinit", Some("-DINIT_STATUS=17")),
        ("signal", Some("-DINIT_SIGNAL")),
        ("reference-category", Some("-DCHECK_GLOBAL_KIND")),
        ("qa.native.alt", Some("-DALTERNATE")),
    ] {
        let mut compiler = Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()));
        compiler.args([
            "-std=c11",
            "-fPIC",
            if cfg!(target_os = "macos") {
                "-bundle"
            } else {
                "-shared"
            },
        ]);
        if let Some(flag) = flag {
            compiler.arg(flag);
        }
        let output = compiler
            .arg("-I")
            .arg(root.join("include"))
            .arg(root.join("tests/fixtures/modules/abi.c"))
            .arg("-o")
            .arg(directory.join(format!(
                "{name}.{}",
                if name == "qa.native.alt" && cfg!(target_os = "macos") {
                    "dylib"
                } else {
                    "so"
                }
            )))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let expected = include_bytes!("fixtures/modules/expected.txt");
    let gnu = std::env::var_os("GNU_EMACS");
    let remacs = Path::new(env!("CARGO_BIN_EXE_remacs"));
    for executable in gnu.as_deref().map(Path::new).into_iter().chain([remacs]) {
        for option in [None, Some("--module-assertions")] {
            assert_eq!(
                String::from_utf8(run(executable, &directory, option)).unwrap(),
                std::str::from_utf8(expected).unwrap(),
                "{} {option:?}",
                executable.display(),
            );
        }
        check_global_reference_diagnostic(executable, &directory);
    }
}
