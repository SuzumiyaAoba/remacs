"""Check native frames and reconnects using the Emacs server protocol."""

import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile

from daemon_server import evaluate, process_gone, wait_for


def native_window_ids(pid, *, onscreen=False):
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
    id_key = pointer.in_dll(graphics, "kCGWindowNumber")

    def number(window, key):
        value = get_entry(window, key)
        n = ctypes.c_int32()
        if value and get_number(value, 3, ctypes.byref(n)):  # kCFNumberSInt32Type
            return n.value
        return None

    options = 1 if onscreen else 0  # kCGWindowListOptionOnScreenOnly or kCGWindowListOptionAll
    windows = copy_windows(options, 0)
    assert windows, "macOS window list unavailable"
    try:
        matches = set()
        for slot in range(get_count(windows)):
            window = get_window(windows, slot)
            if number(window, owner_key) == pid and number(window, layer_key) == 0:
                matches.add(number(window, id_key))
        return matches
    finally:
        release(windows)


def native_windows(pid, *, onscreen=False):
    return len(native_window_ids(pid, onscreen=onscreen))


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
                frame_window_ids = set()

                def editor_windows(*, onscreen=False):
                    # AppKit's input method can create auxiliary windows when
                    # the process becomes active. Track only Emacs frame IDs,
                    # retaining closed IDs to verify their native removal.
                    ids = evaluate(sock, """(delq nil (mapcar (lambda (frame)
                        (let ((id (frame-parameter frame 'outer-window-id)))
                          (when (integerp id) id)))
                        (frame-list)))""")
                    if ids != "nil":
                        frame_window_ids.update(int(value) for value in ids.strip("()").split())
                    return len(frame_window_ids & native_window_ids(editor_pid, onscreen=onscreen))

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
                wait_for(lambda: editor_windows(onscreen=True) == 1, "visible raw AppKit frame")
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
                wait_for(lambda: editor_windows() == 0, "raw AppKit frame to close")
                assert evaluate(sock, initial) == "(nil)"

                window_ids = set()
                for count, name in enumerate(("QA First", "QA Second"), 1):
                    open_frame(sock, name)
                    wait_for(lambda: editor_windows() == count, f"AppKit frame {name}")
                    def outer_id():
                        return evaluate(sock, f'(frame-parameter (qa-frame "{name}") (quote outer-window-id))')

                    wait_for(lambda: (outer_id() or "").isdigit(), f"native window ID for {name}")
                    window_id = int(outer_id())
                    assert window_id > 0 and window_id not in window_ids, window_id
                    window_ids.add(window_id)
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

                catalog_support = evaluate(sock, '''(with-selected-frame (qa-frame "QA First")
                    (list (color-supported-p "labelColor")
                          (color-gray-p "labelColor")
                          (color-supported-p "systemRedColor")
                          (color-gray-p "systemRedColor")
                          (color-supported-p "remacs-no-such-color")))''')
                assert catalog_support == "(t t t nil nil)", catalog_support
                scroll_colors = evaluate(sock, '''(with-selected-frame (qa-frame "QA First")
                    (let* ((first (selected-frame))
                           (second (qa-frame "QA Second"))
                           (before (face-attribute 'scroll-bar :foreground first))
                           (other (frame-parameter second 'scroll-bar-foreground)))
                      (unwind-protect
                          (progn
                            (set-face-attribute 'scroll-bar first :foreground "#123456")
                            (let ((set (frame-parameter first 'scroll-bar-foreground)))
                              (set-face-attribute 'scroll-bar first :foreground 'unspecified)
                              (list set (frame-parameter first 'scroll-bar-foreground)
                                    (equal other (frame-parameter second 'scroll-bar-foreground)))))
                        (set-face-attribute 'scroll-bar first :foreground before))))''')
                assert scroll_colors == '("#123456" nil t)', scroll_colors

                assert evaluate(sock, initial) == "(ns ns nil)"
                assert evaluate(sock, "qa-frame-hooks") == "(ns before ns before)"
                assert evaluate(sock, '''(eq (frame-terminal (qa-frame "QA First"))
                                              (frame-terminal (qa-frame "QA Second")))''') == "t"
                hidden = evaluate(sock, '''(with-selected-frame (qa-frame "QA First")
                    (let* ((frame (qa-frame "QA Second"))
                           (window (frame-selected-window frame))
                           (buffer (get-buffer-create " *QA Hidden Frame*")))
                      (set-window-buffer window buffer)
                      (set-frame-parameter frame 'no-focus-on-map t)
                      (make-frame-invisible frame)
                      (list (frame-visible-p frame)
                            (get-buffer-window buffer 'visible)
                            (get-buffer-window buffer 0)
                            (get-buffer-window-list buffer 'nomini 'visible)
                            (get-buffer-window-list buffer 'nomini 0)
                            (eq (get-buffer-window buffer t) window)
                            (eq (get-buffer-window buffer frame) window)
                            (equal (get-buffer-window-list buffer 'nomini t)
                                   (list window))
                            (eq (display-buffer buffer '((display-buffer-reuse-window)
                                  (reusable-frames . t) (inhibit-switch-frame . t))) window)
                            (frame-visible-p frame))))''')
                assert hidden == "(nil nil nil nil nil t t t t nil)", hidden
                wait_for(lambda: editor_windows(onscreen=True) == 1, "hidden AppKit frame")
                revealed = evaluate(sock, '''(with-selected-frame (qa-frame "QA First")
                    (let* ((original (selected-frame))
                           (frame (qa-frame "QA Second"))
                           (window (display-buffer (get-buffer " *QA Hidden Frame*")
                                    '(display-buffer-reuse-window (reusable-frames . t)))))
                      (list (eq (window-frame window) frame)
                            (frame-visible-p frame)
                            (eq (selected-frame) original))))''')
                assert revealed == "(t t t)", revealed
                wait_for(lambda: editor_windows(onscreen=True) == 2, "revealed AppKit frame")
                evaluate(sock, '''(progn
                    (kill-buffer " *QA Hidden Frame*")
                    (set-frame-parameter (qa-frame "QA Second") 'no-focus-on-map nil))''')
                popup = evaluate(sock, '''(with-selected-frame (qa-frame "QA First")
                    (let* ((original (selected-frame))
                           (caller (get-buffer-create " *QA Popup Caller*"))
                           (buffer (get-buffer-create " *QA Popup Buffer*"))
                           (pop-up-frames 'graphic-only)
                           (pop-up-windows nil)
                           (pop-up-frame-alist '((name . "QA Display Popup")))
                           selected-on-create)
                      (with-current-buffer caller
                        (let* ((window
                                (save-selected-window
                                  (prog1 (display-buffer buffer
                                          '(nil (dedicated . t)
                                            (window-parameters . ((qa-popup . t)))
                                            (body-function . (lambda (window)
                                              (with-current-buffer (window-buffer window)
                                                (insert "Displayed in AppKit"))))))
                                    (setq selected-on-create (selected-frame)))))
                               (frame (window-frame window)))
                          (list (not (eq frame original))
                                (eq frame selected-on-create)
                                (eq original (selected-frame))
                                (eq caller (current-buffer))
                                (eq window (display-buffer buffer))
                                (eq buffer (window-buffer window))
                                (window-dedicated-p window)
                                (window-parameter window 'qa-popup)
                                (with-current-buffer buffer
                                  (equal (buffer-string) "Displayed in AppKit"))
                                (eq (window-system frame) 'ns)
                                (equal (frame-parameter frame 'name) "QA Display Popup"))))))''')
                assert popup == "(t t t t t t t t t t t)", popup
                wait_for(lambda: editor_windows() == 3, "display-buffer AppKit popup")
                closed = evaluate(sock, '''(let ((frame (qa-frame "QA Display Popup")))
                    (quit-window t (frame-selected-window frame))
                    (prog1 (list (frame-live-p frame) (get-buffer " *QA Popup Buffer*"))
                      (kill-buffer " *QA Popup Caller*")))''')
                assert closed == "(nil nil)", closed
                wait_for(lambda: editor_windows() == 2, "display-buffer AppKit popup to close")
                assert evaluate(sock, '''(let ((text-terminal (frame-terminal terminal-frame))
                                               (ns-terminal (frame-terminal (qa-frame "QA First"))))
                                          (set-terminal-parameter ns-terminal 'qa-terminal 42)
                                          (list (terminal-parameter ns-terminal 'qa-terminal)
                                                (terminal-parameter text-terminal 'qa-terminal)))''') == "(42 nil)"
                suspend_frame = '(with-selected-frame (qa-frame "QA First") (suspend-frame))'
                visibility = '(frame-visible-p (qa-frame "QA First"))'
                evaluate(sock, suspend_frame)
                wait_for(lambda: editor_windows(onscreen=True) == 1
                         and evaluate(sock, visibility) == "icon", "AppKit minimize")
                evaluate(sock, suspend_frame)
                wait_for(lambda: editor_windows(onscreen=True) == 2
                         and evaluate(sock, visibility) == "t", "AppKit restore")
                evaluate(sock, '(delete-frame (qa-frame "QA First"))')
                assert evaluate(sock, initial) == "(ns nil)"
                evaluate(sock, '(delete-frame (qa-frame "QA Second"))')
                assert evaluate(sock, initial) == "(nil)"
                assert evaluate(sock, "(list window-system (eq (selected-frame) terminal-frame))") == "(nil t)"
                wait_for(lambda: editor_windows() == 0, "AppKit windows to close")

                open_frame(sock, "QA Reconnect", " (tool-bar-lines . 0) (vertical-scroll-bars . nil)")
                assert evaluate(sock, initial) == "(ns nil)"
                wait_for(lambda: editor_windows() == 1, "reopened AppKit window")
                overrides = evaluate(sock, '''(with-selected-frame (qa-frame "QA Reconnect")
                       (list (frame-parameter nil 'tool-bar-lines)
                             (frame-parameter nil 'vertical-scroll-bars)))''')
                assert overrides == "(0 nil)", overrides
                # Activating the app for keyboard focus can create AppKit
                # helper surfaces, so count native windows before the switch.
                open_frame(sock, "QA Pop Target")
                wait_for(lambda: editor_windows() == 2, "pop-to-buffer target AppKit frame")
                popup_selection = evaluate(sock, '''(with-selected-frame (qa-frame "QA Reconnect")
                    (let* ((original (selected-frame))
                           (buffer (get-buffer-create " *QA Pop Target Buffer*"))
                           (frame (qa-frame "QA Pop Target"))
                           (window (frame-selected-window frame)))
                      (set-window-buffer window buffer)
                      (let ((pop-selected
                             (and (eq (pop-to-buffer buffer
                                       '(display-buffer-reuse-window (reusable-frames . 0))
                                       t) buffer)
                                  (eq (selected-frame) frame)
                                  (eq (selected-window) window)
                                  (eq (current-buffer) buffer))))
                        (select-frame original 'norecord)
                        (let ((switch-to-buffer-obey-display-actions t)
                              (display-buffer-alist
                               '(("QA Pop Target Buffer" display-buffer-reuse-window
                                  (reusable-frames . 0)))))
                          (list pop-selected
                                (eq (switch-to-buffer buffer t t) buffer)
                                (eq (selected-frame) frame)
                                (eq (selected-window) window)
                                (eq (current-buffer) buffer)
                                (length (frame-list)))))))''')
                assert popup_selection == "(t t t t t 3)", popup_selection
                assert editor_windows(onscreen=True) == 2
                evaluate(sock, '(delete-frame (qa-frame "QA Pop Target"))')
                assert evaluate(sock, initial) == "(ns nil)"
                wait_for(lambda: editor_windows(onscreen=True) == 1,
                         "pop-to-buffer target window to close")
                (root / "visit-other-frame.txt").write_text("Visited in another AppKit frame")
                visited = evaluate(sock, '''(with-selected-frame (qa-frame "QA Reconnect")
                    (let* ((pop-up-frame-alist '((name . "QA File Frame")))
                           (buffer (find-file-other-frame
                                    (expand-file-name "visit-other-frame.txt" user-emacs-directory)))
                           (frame (selected-frame)))
                      (list (eq (window-system frame) 'ns)
                            (equal (frame-parameter frame 'name) "QA File Frame")
                            (eq (window-buffer (selected-window)) buffer)
                            (equal (buffer-string) "Visited in another AppKit frame"))))''')
                assert visited == "(t t t t)", visited
                wait_for(lambda: editor_windows(onscreen=True) == 2,
                         "find-file-other-frame AppKit window")
                preview = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let* ((original (selected-window))
                           (window (split-window-below))
                           (height (window-total-height window))
                           (target (get-buffer-create " *QA Preview Reuse*"))
                           (even-window-sizes nil))
                      (set-window-parameter window 'quit-restore
                                            (list 'other (list (window-buffer window) 1 1 height)
                                                  original (window-buffer window)))
                      (window-resize window -4)
                      (let ((shrunk (window-total-height window)))
                        (let ((displayed (list (= shrunk (- height 4))
                                               (eq (display-buffer-use-some-window
                                                    target (list (cons 'some-window
                                                                       (lambda (_buffer _alist) window))))
                                                   window)
                                               (= (window-total-height window) height)
                                               (eq (window-buffer window) target))))
                          (with-selected-window window
                            (let ((kill-buffer-query-functions (list #'ignore)))
                              (kill-buffer-and-window)))
                          (let ((veto-kept-preview (and (window-live-p window)
                                                       (buffer-live-p target))))
                            (with-selected-window window
                              (kill-buffer-and-window))
                            (append displayed
                                    (list veto-kept-preview
                                          (window-live-p window)
                                          (buffer-live-p target))))))))''')
                assert preview == "(t t t t t nil nil)", preview
                chrome = evaluate(sock, '''(let* ((frame (qa-frame "QA File Frame"))
                           (window (frame-selected-window frame))
                           (buffer (get-buffer-create " *QA Window Chrome*")))
                      (with-current-buffer buffer
                        (setq-local left-margin-width 3 right-margin-width 2
                                    left-fringe-width 7 right-fringe-width 9
                                    fringes-outside-margins t
                                    qa-scroll-context nil)
                        (setq-local window-scroll-functions
                                    (list (lambda (shown start)
                                            (setq-local qa-scroll-context
                                                        (list (eq (current-buffer)
                                                                  (window-buffer shown))
                                                              start
                                                              (window-margins shown)))))))
                      (set-window-buffer window buffer)
                      (list (window-margins window) (window-fringes window)
                            (buffer-local-value 'qa-scroll-context buffer)))''')
                assert chrome == "((3 . 2) (7 9 t nil) (t 1 (3 . 2)))", chrome
                restored = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let ((window (selected-window)))
                      (with-current-buffer (window-buffer window)
                        (setq-local window-point-insertion-type t)
                        (dotimes (_ 30) (insert "abc\\n")))
                      (set-window-start window 9 t)
                      (set-window-point window 14)
                      (set-window-fringes window 7 9 t t)
                      (set-window-scroll-bars window 15 'right 11 'bottom t)
                      (set-window-hscroll window 5)
                      (set-window-vscroll window 3 t)
                      (let ((state (window-state-get window))
                            (bars (window-scroll-bars window)))
                        (with-current-buffer (window-buffer window)
                          (goto-char (point-min))
                          (insert "新規行\\n")
                          (goto-char 18)
                          (insert "追加"))
                        (set-window-start window 1 t)
                        (set-window-point window 1)
                        (set-window-fringes window 0 0 nil nil)
                        (set-window-margins window nil nil)
                        (set-window-scroll-bars window 0 nil 0 nil)
                        (set-window-hscroll window 0)
                        (set-window-vscroll window 0 t)
                        (with-current-buffer (window-buffer window)
                          (setq-local qa-scroll-context nil))
                        (window-state-put state window)
                        (list (window-fringes window)
                              (window-margins window)
                              (and (= (nth 0 bars) 15)
                                   (= (nth 3 bars) 11)
                                   (equal (window-scroll-bars window) bars))
                              (window-hscroll window)
                              (window-vscroll window t)
                              (window-start window)
                              (window-point window)
                              (car (buffer-local-value 'qa-scroll-context
                                                       (window-buffer window)))))))''')
                assert restored == "((7 9 t t) (3 . 2) t 5 3 13 20 t)", restored
                history = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let ((window (selected-window))
                          (previous (generate-new-buffer " *QA Previous Buffer*"))
                          (next (generate-new-buffer " *QA Next Buffer*")))
                      (unwind-protect
                          (let ((entry (with-current-buffer previous
                                         (insert "abc")
                                         (list previous (copy-marker 1) (copy-marker 3)))))
                            (set-window-prev-buffers window (list entry))
                            (set-window-next-buffers window (list next))
                            (let ((state (window-state-get window t)))
                              (set-window-prev-buffers window nil)
                              (set-window-next-buffers window nil)
                              (window-state-put state window)
                              (let ((restored (car (window-prev-buffers window))))
                                (list (eq (car restored) previous)
                                      (marker-position (nth 1 restored))
                                      (marker-position (nth 2 restored))
                                      (equal (window-next-buffers window) (list next))))))
                        (kill-buffer previous)
                        (kill-buffer next))))''')
                assert history == "(t 1 3 t)", history
                missing = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let* ((original (window-buffer))
                           (window (split-window-below))
                           (buffer (generate-new-buffer " *QA Killed Layout Buffer*"))
                           (name (buffer-name buffer))
                           (window-restore-killed-buffer-windows nil))
                      (set-window-buffer window buffer)
                      (let ((state (window-state-get nil t)))
                        (kill-buffer buffer)
                        (window-state-put state (frame-root-window) t)
                        (list (one-window-p)
                              (eq (window-buffer) original)
                              (get-buffer name)))))''')
                assert missing == "(t t nil)", missing
                too_small = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (save-window-excursion
                      (let* ((first (selected-window))
                             (target (split-window first -12 'right))
                             (window-combination-limit t)
                             (donor (split-window first nil 'right))
                             (group (window-parent donor))
                             (state (window-state-get group t))
                             (count (length (window-list nil 'nomini)))
                             (buffer (window-buffer target)))
                        (list (= (cdr (assq 'pixel-width state)) (window-pixel-width group))
                              (> (cdr (assq 'pixel-width state)) (cdr (assq 'total-width state)))
                              (condition-case err
                                  (progn (window-state-put state target) nil)
                                (error (and (string-match-p "too small to accommodate state"
                                                            (error-message-string err))
                                            t)))
                              (and (window-live-p target)
                                   (= count (length (window-list nil 'nomini)))
                                   (eq buffer (window-buffer target)))))))''')
                assert too_small == "(t t t t)", too_small
                geometry = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (save-window-excursion
                      (let* ((first (selected-window))
                             (window-resize-pixelwise t)
                             (width (+ (* 24 (frame-char-width)) 3))
                             (second (split-window first width 'right t))
                             (before (mapcar #'window-pixel-edges (window-list nil 'nomini)))
                             (state (window-state-get nil t))
                             (pixel-width (window-pixel-width first)))
                        (window-state-put state (frame-root-window))
                        (list (windowp second)
                              (= pixel-width width)
                              (equal before
                                     (mapcar #'window-pixel-edges (window-list nil 'nomini)))))))''')
                assert geometry == "(t t t)", geometry
                scaled = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (save-window-excursion
                      (let* ((first (selected-window))
                             (window-resize-pixelwise t)
                             (wanted (+ (* 32 (frame-char-width)) 3))
                             (target (split-window first (- wanted) 'right t))
                             (window-combination-limit t)
                             (donor (split-window first nil 'right t))
                             (state (window-state-get (window-parent donor) t))
                             (extent (window-pixel-width target))
                             (expected (round (* extent (window-normal-size first t)))))
                        (window-state-put state target)
                        (let ((restored (nthcdr 2 (window-list nil 'nomini first))))
                          (list (= extent wanted)
                                (= (window-pixel-width (car restored)) expected)
                                (= (apply #'+ (mapcar #'window-pixel-width restored)) extent))))))''')
                assert scaled == "(t t t)", scaled
                restored_selection = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let ((buffer (generate-new-buffer " *QA Restored Selection*")))
                      (unwind-protect
                          (save-window-excursion
                            (let ((other (split-window-below)))
                              (switch-to-buffer buffer)
                              (insert "selection")
                              (goto-char 4)
                              (window-state-put (window-state-get (selected-window)) other)
                              (list (eq (selected-window) other)
                                    (eq (current-buffer) buffer)
                                    (point))))
                        (kill-buffer buffer))))''')
                assert restored_selection == "(t t 4)", restored_selection
                cross_frame = evaluate(sock, '''(let* ((source (qa-frame "QA File Frame"))
                           (destination (qa-frame "QA Reconnect"))
                           (config (current-window-configuration destination))
                           (buffer (generate-new-buffer " *QA Cross-frame Layout*")))
                      (unwind-protect
                          (let ((state (with-selected-frame source
                                         (save-window-excursion
                                           (switch-to-buffer buffer)
                                           (insert "cross-frame")
                                           (goto-char 4)
                                           (split-window-below)
                                           (window-state-get nil t)))))
                            (with-selected-frame source
                              (window-state-put state (frame-root-window destination) t)
                              (list (eq (selected-frame) destination)
                                    (eq (current-buffer) buffer)
                                    (eq (window-buffer) buffer)
                                    (point))))
                        (set-window-configuration config)
                        (kill-buffer buffer))))''')
                assert cross_frame == "(t t t 4)", cross_frame
                swapped = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (save-window-excursion
                      (let* ((first (selected-window))
                             (window-resize-pixelwise t)
                             (width (+ (* 24 (frame-char-width)) 3))
                             (second (split-window first width 'right t))
                             (text-width (window-text-width first t))
                             (widths (mapcar #'window-pixel-width (list first second))))
                        (window-swap-states first second t)
                        (list (> text-width (window-text-width second))
                              (equal (reverse widths)
                                     (mapcar #'window-pixel-width (list first second)))))))''')
                assert swapped == "(t t)", swapped
                appearance = evaluate(sock, '''(with-selected-frame (qa-frame "QA File Frame")
                    (let* ((frame (selected-frame))
                           (old (list (assq 'background-color (frame-parameters frame))
                                      (cons 'ns-appearance (frame-parameter frame 'ns-appearance)))))
                      (unwind-protect
                          (progn
                            (modify-frame-parameters frame '((background-color . "windowBackgroundColor")
                                                            (ns-appearance . light)))
                            (frame-set-background-mode frame)
                            (let ((light (frame-parameter frame 'background-mode)))
                              (set-frame-parameter frame 'ns-appearance 'dark)
                              (let ((dark (frame-parameter frame 'background-mode)))
                                (modify-frame-parameters frame '((ns-appearance . light)
                                                                (background-color . "windowBackgroundColor")))
                                (list light dark (frame-parameter frame 'background-mode)))))
                        (modify-frame-parameters frame old))))''')
                assert appearance == "(light dark light)", appearance
                evaluate(sock, '(delete-frame (qa-frame "QA File Frame"))')
                evaluate(sock, '(kill-buffer " *QA Window Chrome*")')
                wait_for(lambda: editor_windows(onscreen=True) == 1,
                         "find-file-other-frame AppKit window to close")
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
