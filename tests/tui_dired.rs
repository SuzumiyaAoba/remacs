//! Dired session via the scripted KeyIo loop: `M-x dired`, land on a
//! file line with C-s, `f` visits it.  Repro for
//! `wrong-type-argument stringp t` seen when selecting a file.
use remacs::lisp::Interp;
use remacs::term::{KeyIo, render_grid};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

struct ScriptIo {
    keys: VecDeque<i128>,
    echoes: Rc<RefCell<Vec<String>>>,
}

impl KeyIo for ScriptIo {
    fn poll_key(&mut self, _d: Duration) -> io::Result<Option<i128>> {
        match self.keys.pop_front() {
            Some(k) => Ok(Some(k)),
            None => Err(io::Error::new(io::ErrorKind::TimedOut, "script done")),
        }
    }
    fn unread(&mut self, k: i128) {
        self.keys.push_front(k);
    }
    fn render(&mut self, i: &Interp) -> io::Result<()> {
        let (w, h) = self.size();
        let _ = render_grid(i, w, h);
        Ok(())
    }
    fn draw_echo(&mut self, text: &str) -> io::Result<()> {
        self.echoes.borrow_mut().push(text.to_string());
        Ok(())
    }
    fn size(&self) -> (usize, usize) {
        (80, 24)
    }
}

const C_X: i128 = 24;
const RET: i128 = b'\r' as i128;
const META: i128 = 0x0800_0000;
const C_S: i128 = 19;

fn keys(script: &mut Vec<i128>, s: &str) {
    script.extend(s.chars().map(|c| c as i128));
}

fn run_on_big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("test thread panicked");
}

fn fixture_directory(i: &mut Interp) -> PathBuf {
    let remacs::lisp::Value::Str(directory) =
        i.eval_str("(make-temp-file \"remacs-tui-dired-\" t)").unwrap()
    else {
        panic!("make-temp-file should return a directory name");
    };
    PathBuf::from(directory.borrow().to_unicode_lossy())
}

fn open_dired(directory: &std::path::Path) -> Vec<i128> {
    let mut script = vec![META | 'x' as i128];
    keys(&mut script, "dired");
    script.push(RET);
    keys(&mut script, &format!("{}/", directory.display()));
    script.push(RET);
    script
}

#[test]
fn tui_dired_select_file() {
    run_on_big_stack(move || {
        let mut i = Interp::new();
        let directory = fixture_directory(&mut i);
        std::fs::write(directory.join("aaa.txt"), "x\n").unwrap();

        let mut script = open_dired(&directory);
        // C-s aaa RET to land on the file line, then `f' to visit.
        script.push(C_S);
        keys(&mut script, "aaa.txt");
        script.push(RET); // exit isearch
        keys(&mut script, "f"); // dired-find-file on a real file
        script.extend([C_X, 3]);
        let echoes = Rc::new(RefCell::new(Vec::new()));
        let io = ScriptIo {
            keys: script.into(),
            echoes: echoes.clone(),
        };
        let result = remacs::term::run_editor_with(io, &mut i);
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(result.is_ok(), "{result:?}, echoes: {:?}", echoes.borrow());
        let visited = i.eval_str("(list (buffer-name) (buffer-string))").unwrap();
        assert_eq!(i.prin1_to_string(&visited), "(\"aaa.txt\" \"x\n\")");
        assert!(i.quit_editor);
    })
}

#[test]
fn tui_dired_visits_child_and_returns_to_parent() {
    run_on_big_stack(|| {
        let mut i = Interp::new();
        let directory = fixture_directory(&mut i);
        std::fs::create_dir(directory.join("qa-child")).unwrap();
        i.eval_str("(add-hook 'dired-mode-hook
                       (lambda () (when (string-suffix-p \"/qa-child/\" default-directory)
                                    (setq qa-dired-visited-child t))))")
            .unwrap();

        let mut script = open_dired(&directory);
        script.push(C_S);
        keys(&mut script, "qa-child");
        script.extend([RET, RET, '^' as i128, C_X, 3]);
        let echoes = Rc::new(RefCell::new(Vec::new()));
        let io = ScriptIo {
            keys: script.into(),
            echoes: echoes.clone(),
        };
        let result = remacs::term::run_editor_with(io, &mut i);
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(result.is_ok(), "{result:?}, echoes: {:?}", echoes.borrow());
        let state = i.eval_str("(list (bound-and-true-p qa-dired-visited-child)
                                      major-mode (buffer-name))").unwrap();
        assert_eq!(
            i.prin1_to_string(&state),
            format!("(t dired-mode \"{}\")", directory.file_name().unwrap().to_str().unwrap())
        );
        assert!(i.quit_editor);
    });
}
