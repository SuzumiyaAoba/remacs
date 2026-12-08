"""Exercise native WebKit input, navigation, and Lisp downloads on a local fixture."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from socketserver import TCPServer
import os
import subprocess
import sys
import tempfile
import threading


class FixtureServer(ThreadingHTTPServer):
    def server_bind(self):
        # This fixture uses a numeric loopback address and needs no DNS.
        TCPServer.server_bind(self)
        self.server_name = self.server_address[0]
        self.server_port = self.server_address[1]


class BrowserFixture(BaseHTTPRequestHandler):
    def do_GET(self):
        print("HTTP", self.path, flush=True)
        route = self.path
        if route == "/redirect":
            self.send_response(302)
            self.send_header("Location", "/target")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if route == "/start":
            body = b"""<!doctype html><meta charset=utf-8><title>WebKit Actions</title>
<input id="edit"><a id="open" href="/redirect" target="_blank">Open</a>
<div style="height: 1400px"></div><p id="first">Needle</p>
<div style="height: 1800px"></div><p id="second">Needle</p>
<div style="height: 1300px"></div>"""
        elif route == "/target":
            body = b'<!doctype html><title>WebKit Target</title><p>same widget</p>'
        elif route == "/sandbox":
            body = b'<!doctype html><title>WebKit Sandbox</title>'
        elif route == "/allow-scripts":
            body = b'<!doctype html><title>WebKit Scripts</title>'
        elif route == "/download":
            body = "WebKit ダウンロード\n".encode()
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8" if route == "/download" else "text/html")
        if route == "/download":
            self.send_header("Content-Disposition", 'attachment; filename="remacs-fixture.txt"')
        elif route == "/sandbox":
            self.send_header("Content-Security-Policy", "sandbox allow-scripts")
            self.send_header("Content-Security-Policy", "img-src 'none'; sandbox allow-same-origin")
        elif route == "/allow-scripts":
            self.send_header("Content-Security-Policy", "sandbox allow-scripts")
            self.send_header("Content-Security-Policy-Report-Only", "sandbox")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


LISP = r''';;; -*- lexical-binding: t; -*-
(require 'xwidget)
(defvar qa-webkit-widget nil)
(defvar qa-webkit-stage 'begin)
(defvar qa-webkit-redirected nil)
(defun qa-webkit-log (format-string &rest args)
  (princ (apply #'format (concat format-string "\n") args) #'external-debugging-output))
(defun qa-webkit-fail (reason)
  (qa-webkit-log "FAIL %S: %S" qa-webkit-stage reason)
  (kill-emacs 25))
(defun qa-webkit-js (script callback)
  (xwidget-webkit-execute-script qa-webkit-widget script callback))
(defun qa-webkit-read-search (callback)
  (run-at-time 0.35 nil
               (lambda ()
                 (qa-webkit-js
                  "[window.getSelection().anchorNode?.parentElement?.id ?? '', window.getSelection().toString(), window.scrollY]"
                  callback))))
(defun qa-webkit-search-again (result)
  (qa-webkit-log "SEARCH %S" result)
  (unless (equal (aref result 0) "first") (qa-webkit-fail result))
  (xwidget-webkit-next-result qa-webkit-widget)
  (qa-webkit-read-search #'qa-webkit-search-previous))
(defun qa-webkit-search-previous (result)
  (qa-webkit-log "NEXT %S" result)
  (unless (equal (aref result 0) "second") (qa-webkit-fail result))
  (xwidget-webkit-previous-result qa-webkit-widget)
  (qa-webkit-read-search #'qa-webkit-finish-search))
(defun qa-webkit-finish-search (result)
  (qa-webkit-log "PREVIOUS %S" result)
  (unless (equal (aref result 0) "first") (qa-webkit-fail result))
  (xwidget-webkit-finish-search qa-webkit-widget)
  (qa-webkit-read-search #'qa-webkit-send-key))
(defun qa-webkit-send-key (result)
  (qa-webkit-log "FINISH %S" result)
  (unless (and (equal (aref result 1) "")
               (condition-case problem
                   (progn (xwidget-webkit-next-result qa-webkit-widget) nil)
                 (error (string-match-p "no ongoing search" (error-message-string problem)))))
    (qa-webkit-fail result))
  (setq qa-webkit-stage 'key)
  (qa-webkit-js
   "var e=document.querySelector('#edit'); e.focus(); e.value='A'; e.setSelectionRange(1,1); var keyLog=[]; e.addEventListener('keydown', event => keyLog.push(event.key)); true"
   (lambda (_)
     (xwidget-perform-lispy-event qa-webkit-widget ?x)
     (xwidget-perform-lispy-event qa-webkit-widget 'left)
     (xwidget-perform-lispy-event qa-webkit-widget ?日)
     (run-at-time 0.5 nil
                  (lambda ()
                    (qa-webkit-js "[document.querySelector('#edit').value,keyLog]"
                                  #'qa-webkit-click-popup))))))
(defun qa-webkit-click-popup (result)
  (qa-webkit-log "KEY %S" result)
  (unless (equal result ["A日x" ["x" "ArrowLeft" "日"]]) (qa-webkit-fail result))
  (setq qa-webkit-stage 'popup)
  (qa-webkit-js "document.querySelector('#open').click(); true" (lambda (_) nil)))
(defun qa-webkit-navigate (path)
  (xwidget-webkit-goto-uri qa-webkit-widget (concat (getenv "QA_WEBKIT_BASE") path)))
(defun qa-webkit-download (result)
  (unless (and (numberp result) (= result 42)) (qa-webkit-fail result))
  (qa-webkit-log "CSP allow-scripts returned %S" result)
  (setq qa-webkit-stage 'download)
  (qa-webkit-navigate "/download"))
(defun qa-webkit-notice (widget kind)
  (qa-webkit-log "EVENT %S %S" kind (nthcdr 3 last-input-event))
  (when (and (eq kind 'load-changed) (equal (nth 3 last-input-event) "load-redirected"))
    (setq qa-webkit-redirected t))
  (if (eq kind 'download-callback)
      (let ((details (nthcdr 3 last-input-event))
            (destination (getenv "QA_WEBKIT_FILE")))
        (unless (equal (cdr details) '("text/plain" "remacs-fixture.txt"))
          (qa-webkit-fail details))
        (cl-letf (((symbol-function 'read-file-name) (lambda (&rest _) destination)))
          (xwidget-webkit-callback widget kind))
        (with-temp-buffer
          (insert-file-contents destination)
          (unless (equal (buffer-string) "WebKit ダウンロード\n")
            (qa-webkit-fail (buffer-string))))
        (qa-webkit-log "WEBKIT ACTIONS OK")
        (kill-emacs 0))
    (condition-case problem
        (xwidget-webkit-callback widget kind)
      (error (qa-webkit-fail problem)))))
(defun qa-webkit-tick ()
  (pcase qa-webkit-stage
    ('begin (when (and (xwidget-view-lookup qa-webkit-widget)
                       (equal (xwidget-webkit-title qa-webkit-widget) "WebKit Actions"))
              (setq qa-webkit-stage 'search)
              (xwidget-webkit-search "needle" qa-webkit-widget t nil nil)
              (qa-webkit-read-search #'qa-webkit-search-again)))
    ('popup (when (and qa-webkit-redirected
                      (equal (xwidget-webkit-title qa-webkit-widget) "WebKit Target"))
              (qa-webkit-log "POPUP %S" (xwidget-webkit-uri qa-webkit-widget))
              (setq qa-webkit-stage 'sandbox)
              (qa-webkit-navigate "/sandbox")))
    ('sandbox (when (equal (xwidget-webkit-title qa-webkit-widget) "WebKit Sandbox")
                (qa-webkit-js "41+1" #'qa-webkit-fail)
                (unless (equal (current-message) "Javascript is blocked by 'CSP: sandbox'.")
                  (qa-webkit-fail (current-message)))
                (qa-webkit-log "CSP sandbox blocked Lisp JavaScript")
                (setq qa-webkit-stage 'allow-scripts)
                (qa-webkit-navigate "/allow-scripts")))
    ('allow-scripts (when (equal (xwidget-webkit-title qa-webkit-widget) "WebKit Scripts")
                      (setq qa-webkit-stage 'script-result)
                      (qa-webkit-js "41+1" #'qa-webkit-download))))
  (run-at-time 0.2 nil #'qa-webkit-tick))
(xwidget-webkit-browse-url (concat (getenv "QA_WEBKIT_BASE") "/start") t)
(setq qa-webkit-widget (xwidget-webkit-last-session))
(xwidget-put qa-webkit-widget 'callback #'qa-webkit-notice)
(run-at-time 0.2 nil #'qa-webkit-tick)
(run-at-time 30 nil (lambda () (qa-webkit-fail (list (xwidget-webkit-uri qa-webkit-widget)
                                                  :redirect-event qa-webkit-redirected))))
'''


def main():
    runner = [Path(sys.argv[1]).resolve()]
    if len(sys.argv) == 3:
        runner = ["/usr/bin/arch", sys.argv[2], *runner]
    with tempfile.TemporaryDirectory(prefix="remacs-webkit-actions-") as tmp:
        root = Path(tmp)
        script = root / "qa.el"
        script.write_text(LISP)
        with FixtureServer(("127.0.0.1", 0), BrowserFixture) as web:
            thread = threading.Thread(target=web.serve_forever)
            thread.start()
            try:
                env = {
                    **os.environ,
                    "QA_WEBKIT_BASE": f"http://127.0.0.1:{web.server_port}",
                    "QA_WEBKIT_FILE": str(root / "downloaded.txt"),
                }
                return subprocess.run(
                    [*runner, "-Q", "--init-directory", root, "-l", script], env=env, cwd=root
                ).returncode
            finally:
                web.shutdown()
                thread.join()


if __name__ == "__main__":
    sys.exit(main())
