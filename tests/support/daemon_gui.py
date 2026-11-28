"""Check native frames and reconnects using the Emacs server protocol."""

import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile

from daemon_server import evaluate, process_gone, wait_for


def native_windows(pid):
    frameworks = "/System/Library/Frameworks"
    graphics = ctypes.CDLL(f"{frameworks}/CoreGraphics.framework/CoreGraphics")
    foundation = ctypes.CDLL(f"{frameworks}/CoreFoundation.framework/CoreFoundation")
    pointer = ctypes.c_void_p
    index = ctypes.c_long
    copy_windows = graphics.CGWindowListCopyWindowInfo
    copy_windows.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    copy_windows.restype = pointer
    get_count = foundation.CFArrayGetCount
    get_count.argtypes = [pointer]
    get_count.restype = index
    get_window = foundation.CFArrayGetValueAtIndex
    get_window.argtypes = [pointer, index]
    get_window.restype = pointer
    get_entry = foundation.CFDictionaryGetValue
    get_entry.argtypes = [pointer, pointer]
    get_entry.restype = pointer
    get_number = foundation.CFNumberGetValue
    get_number.argtypes = [pointer, index, pointer]
    get_number.restype = ctypes.c_bool
    release = foundation.CFRelease
    release.argtypes = [pointer]
    release.restype = None
    owner_key = pointer.in_dll(graphics, "kCGWindowOwnerPID")
    layer_key = pointer.in_dll(graphics, "kCGWindowLayer")

    def number(window, key):
        value = get_entry(window, key)
        n = ctypes.c_int32()
        if value and get_number(value, 3, ctypes.byref(n)):  # kCFNumberSInt32Type
            return n.value
        return None

    windows = copy_windows(0, 0)  # kCGWindowListOptionAll
    assert windows, "macOS window list unavailable"
    try:
        matches = 0
        for slot in range(get_count(windows)):
            window = get_window(windows, slot)
            if number(window, owner_key) == pid and number(window, layer_key) == 0:
                matches += 1
        return matches
    finally:
        release(windows)


def open_frame(sock, name, parameters=""):
    result = evaluate(
        sock,
        f'''(if (and (eq window-system 'ns) (display-graphic-p)
                    (equal (frame-parameter nil 'name) "{name}")
                    (not (eq (frame-terminal) (frame-terminal terminal-frame)))
                    (eq (terminal-live-p (frame-terminal)) 'ns)
                    (eq (terminal-live-p (frame-terminal terminal-frame)) t)
                    (equal (frame-parameter nil 'display) (terminal-name)))
                 'client-ready
               (list window-system (window-system) (frame-parameters)))''',
        ("-display", "ns", "-window-system", "-nowait",
         "-frame-parameters", f'((name . "{name}"){parameters})'),
    )
    assert result == "client-ready", result


def check(binary, mode):
    with tempfile.TemporaryDirectory(prefix="remacs-daemon-gui-", dir="/tmp") as tmp:
        root = Path(tmp)
        sock = root / "gui-qa"
        foreground = mode == "--fg-daemon"
        architecture = os.environ.get("REMACS_DAEMON_TEST_ARCH")
        startup_timeout = 45 if architecture == "x86_64" else 24
        with (root / "startup.log").open("w+b") as log:
            editor = subprocess.Popen(
                [binary, "-Q", f"{mode}=gui-qa", "--init-directory", tmp, "--eval",
                 "(progn (setq server-socket-dir user-emacs-directory server-use-tcp nil) "
                 "(defvar qa-frame-hooks nil) "
                 "(add-hook 'before-make-frame-hook (lambda () (push 'before qa-frame-hooks))) "
                 "(add-hook 'after-make-frame-functions "
                 "(lambda (frame) (push (window-system frame) qa-frame-hooks))) "
                 "(defun qa-frame (name) (car (filtered-frame-list "
                 "(lambda (frame) (equal (frame-parameter frame 'name) name))))))"],
                cwd=root, env={**os.environ, "HOME": tmp},
                stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            )
            try:
                if foreground:
                    wait_for(lambda: sock.is_socket() or editor.poll() is not None,
                             "foreground server socket", startup_timeout)
                    assert editor.poll() is None, editor.returncode
                else:
                    assert editor.wait(timeout=startup_timeout) == 0, editor.returncode
                assert sock.is_socket()
                editor_pid = int(evaluate(sock, "(emacs-pid)"))
                if architecture:
                    assert evaluate(sock, f'(string-prefix-p "{architecture}-" system-configuration)') == "t"
                initial = "(mapcar #'window-system (frame-list))"
                assert evaluate(sock, initial) == "(nil)"
                assert evaluate(sock, "(list blink-cursor-mode tool-bar-mode)") == "(t t)"
                assert native_windows(editor_pid) == 0
                assert evaluate(sock, "(x-display-list)") == "nil"
                assert evaluate(sock, '(progn (x-open-connection "ns") (x-display-list))') == '("ns")'
                assert native_windows(editor_pid) == 0
                pending_close = evaluate(sock, '''(list (x-close-connection nil)
                                                       (read-event nil nil 1))''')
                assert pending_close == r"(nil \268435457)", pending_close
                display_info = evaluate(sock, '''(let ((display (car (x-display-list))))
                    (list (> (x-display-pixel-width display) 0)
                          (> (x-display-pixel-height display) 0)
                          (integerp (x-display-mm-width display))
                          (integerp (x-display-mm-height display))
                          (x-display-screens display)
                          (condition-case e (display-pixel-width display)
                            (error (eq (car e) 'error)))))''')
                assert display_info == "(t t t t 1 t)", display_info
                monitors = evaluate(sock, '''(let* ((terminal (catch 'ns
                       (dolist (candidate (terminal-list))
                         (when (eq (terminal-live-p candidate) 'ns)
                           (throw 'ns candidate)))))
                       (monitors (display-monitor-attributes-list terminal)))
                  (list (not (null monitors))
                        (equal monitors (ns-display-monitor-attributes-list terminal))
                        (not (memq nil (mapcar (lambda (monitor)
                             (and (equal (cdr (assq 'source monitor)) "NS")
                                  (null (cdr (assq 'frames monitor)))))
                           monitors)))))''')
                assert monitors == "(t t t)", monitors
                raw_frame = evaluate(sock, '''(let* ((frame (x-create-frame
                                    '((name . "QA Raw") (width . 72) (height . 27))))
                          (entity (find-font (font-spec :family "Menlo" :weight 'bold) frame))
                          (font (open-font entity 14 frame))
                          (glyph (aref (font-get-glyphs font 0 1 "A") 0))
                          (replacement (aref (font-get-glyphs font 0 1 "�") 0))
                          (text (string ?e #x301))
                          (accent (font-shape-gstring
                                    (composition-get-gstring 0 2 font text) 'L2R)))
                     (list (window-system frame) (terminal-live-p (frame-terminal frame))
                           qa-frame-hooks (font-get font :type)
                           (aref (font-info font frame) 2) (font-has-char-p font ?A frame)
                           (aref glyph 3) (aref glyph 4)
                           (equal (font-variation-glyphs font ?日)
                                  (list (cons #xE0100 (aref replacement 3))))
                           (and (eq accent (composition-get-gstring 0 2 font text))
                                (equal (substring (aref accent 2) 0 2) [0 1]))))''')
                assert raw_frame == "(ns ns nil mac-ct 14 t 36 8 t t)", raw_frame
                wait_for(lambda: native_windows(editor_pid) == 1, "raw AppKit frame")
                def raw_size():
                    return evaluate(sock, '''(let ((frame (qa-frame "QA Raw")))
                        (list (frame-width frame) (frame-height frame)
                              (frame-total-cols frame) (frame-text-cols frame)
                              (frame-pixel-width frame) (frame-pixel-height frame)
                              (frame-text-width frame) (frame-text-height frame)))''')

                expected_raw_size = "(72 27 77 72 539 382 504 378)"
                wait_for(lambda: raw_size() == expected_raw_size,
                         "decorated raw AppKit frame geometry")
                evaluate(sock, '(delete-frame (qa-frame "QA Raw"))')
                wait_for(lambda: native_windows(editor_pid) == 0, "raw AppKit frame to close")
                assert evaluate(sock, initial) == "(nil)"

                for count, name in enumerate(("QA First", "QA Second"), 1):
                    open_frame(sock, name)
                    wait_for(lambda: native_windows(editor_pid) == count, f"AppKit frame {name}")
                    settings = evaluate(sock, f'''(with-selected-frame (qa-frame "{name}")
                        (list (window-system) blink-cursor-mode tool-bar-mode
                              (frame-parameter nil 'tool-bar-lines)
                              (frame-parameter nil 'vertical-scroll-bars)
                              (> (length (default-value 'tool-bar-map)) 1)))''')
                    assert settings == "(ns t t 1 right t)", settings
                    style = evaluate(sock, f'''(with-selected-frame (qa-frame "{name}")
                        (let ((font (frame-parameter nil 'font))
                              (height (face-attribute 'default :height nil)))
                          (list (face-attribute 'default :foreground nil)
                                (face-attribute 'default :background nil)
                                (face-attribute 'cursor :background nil)
                                (frame-parameter nil 'background-mode)
                                (and (stringp font) (not (equal font "tty"))
                                     (integerp height) (> height 1)))))''')
                    assert style == '("Black" "White" "black" light t)', style

                assert evaluate(sock, initial) == "(ns ns nil)"
                assert evaluate(sock, "qa-frame-hooks") == "(ns before ns before)"
                assert evaluate(sock, '''(eq (frame-terminal (qa-frame "QA First"))
                                              (frame-terminal (qa-frame "QA Second")))''') == "t"
                assert evaluate(sock, '''(let ((text-terminal (frame-terminal terminal-frame))
                                               (ns-terminal (frame-terminal (qa-frame "QA First"))))
                                          (set-terminal-parameter ns-terminal 'qa-terminal 42)
                                          (list (terminal-parameter ns-terminal 'qa-terminal)
                                                (terminal-parameter text-terminal 'qa-terminal)))''') == "(42 nil)"
                suspend_frame = '(with-selected-frame (qa-frame "QA First") (suspend-frame))'
                visibility = '(frame-visible-p (qa-frame "QA First"))'
                evaluate(sock, suspend_frame)
                wait_for(lambda: evaluate(sock, visibility) == "icon", "AppKit minimize")
                evaluate(sock, suspend_frame)
                wait_for(lambda: evaluate(sock, visibility) == "t", "AppKit restore")
                evaluate(sock, '(delete-frame (qa-frame "QA First"))')
                assert evaluate(sock, initial) == "(ns nil)"
                evaluate(sock, '(delete-frame (qa-frame "QA Second"))')
                assert evaluate(sock, initial) == "(nil)"
                assert evaluate(sock, "(list window-system (eq (selected-frame) terminal-frame))") == "(nil t)"
                wait_for(lambda: native_windows(editor_pid) == 0, "AppKit windows to close")

                open_frame(sock, "QA Reconnect", " (tool-bar-lines . 0) (vertical-scroll-bars . nil)")
                assert evaluate(sock, initial) == "(ns nil)"
                wait_for(lambda: native_windows(editor_pid) == 1, "reopened AppKit window")
                overrides = evaluate(sock, '''(with-selected-frame (qa-frame "QA Reconnect")
                       (list (frame-parameter nil 'tool-bar-lines)
                             (frame-parameter nil 'vertical-scroll-bars)))''')
                assert overrides == "(0 nil)", overrides
                pending_close = evaluate(sock, '''(with-selected-frame (qa-frame "QA Reconnect")
                       (list (x-close-connection (frame-terminal)) (read-event nil nil 1)))''')
                assert pending_close == "(nil ns-power-off)", pending_close
                if foreground:
                    editor.send_signal(signal.SIGTERM)
                    assert editor.wait(timeout=5) == signal.SIGTERM, editor.returncode
                else:
                    evaluate(sock, "(kill-emacs 0)")
                    wait_for(lambda: process_gone(editor_pid), "background daemon exit")
                assert not sock.exists(), sock
            except BaseException:
                log.seek(0)
                sys.stderr.write(log.read(64 * 1024).decode(errors="replace"))
                raise
            finally:
                # The external guard tracks the daemon's separate session.
                if sock.is_socket():
                    try:
                        evaluate(sock, "(kill-emacs 0)")
                    except (OSError, RuntimeError):
                        pass
                if editor.poll() is None:
                    editor.kill()
                    editor.wait(timeout=3)


if __name__ == "__main__":
    check(*sys.argv[1:])
