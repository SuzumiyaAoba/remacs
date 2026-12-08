;;; -*- lexical-binding: t; -*-
(defvar qa220-peer nil)
(defun qa220-log (_server peer _message) (setq qa220-peer peer))
(defun qa220-filter (process text)
  (process-put process 'text (concat (process-get process 'text) text)))

(defun qa220-run (family host nowait function &optional wildcard close-early client-local)
  (let* ((before (process-list)) server client (qa220-peer nil)
         (directory (and (eq family 'local) (make-temp-file "/tmp/qa220-" t)))
         (path (and directory (expand-file-name "socket" directory))))
    (unwind-protect
        (progn
          (setq server (apply #'make-network-process
                              (append (list :name "qa220-server" :family family :server t :noquery t :coding 'binary
                                            :filter #'ignore :sentinel #'ignore :log #'qa220-log)
                                      (if path (list :service path)
                                        (list :host (if (eq family 'ipv6) (if wildcard "::" "::1")
                                                      (if wildcard "0.0.0.0" "127.0.0.1")) :service 0)))))
          (setq client (apply #'make-network-process
                              (append (when client-local (list :local (if path (expand-file-name "ignored" directory) [0 0 0 0 0])))
                                      (list :name "qa220-client" :family family :coding 'binary :noquery t
                                            :filter #'ignore :sentinel #'ignore)
                                      (if path (list :service path)
                                        (list :host host :service (process-contact server :service) :nowait nowait)))))
          (when close-early (delete-process client))
          (let ((deadline (+ (float-time) 3)))
            (while (and (not qa220-peer) (< (float-time) deadline)) (accept-process-output nil 0.01)))
          (unless qa220-peer (error "No accepted contact-test peer"))
          (funcall function server client qa220-peer))
      (dolist (process (process-list))
        (unless (memq process before) (ignore-errors (delete-process process))))
      (when (and path (file-exists-p path)) (delete-file path))
      (when directory (delete-directory directory)))))

(defun qa220-ip (address) (and (vectorp address) (butlast (append address nil))))
(defun qa220-port (address) (and (vectorp address) (aref address (1- (length address)))))

(defun qa220-inet (server client peer)
  (let ((sl (process-contact server :local)) (cl (process-contact client :local))
        (cr (process-contact client :remote)) (pl (process-contact peer :local))
        (pr (process-contact peer :remote)))
    (list (process-contact client :host) (process-contact peer :host) (process-contact peer :family)
          (qa220-ip sl) (qa220-ip cr)
          (mapcar #'vectorp (list sl cl cr pl pr))
          (list (equal cl pr) (equal cr pl) (equal (qa220-port sl) (qa220-port pl))
                (equal (qa220-port cr) (qa220-port sl))
                (equal (process-contact client :service) (qa220-port sl))
                (equal (process-contact peer :service) (qa220-port cl)))
          (list (eq (process-contact server :server) t) (null (process-contact client :server))
                (null (process-contact peer :server))
                (eq (process-contact server t) (process-contact server t))
                (eq (process-contact peer t) (process-contact peer t))
                (not (eq (process-contact server t) (process-contact peer t)))
                (eq (process-contact peer :coding) 'binary) (eq (process-contact peer :log) #'qa220-log)))))

(defun qa220-expected (client-host peer-host family server-ip remote-ip)
  (list client-host peer-host family server-ip remote-ip '(t t t t t) '(t t t t t t) '(t t t t t t t t)))

(defun qa220-local (server client peer)
  (let ((path (process-contact server :service)) (anonymous (process-contact client :local)))
    (list (null (process-contact server :host)) (null (process-contact client :host))
          (eq (process-contact peer :host) t)
          (equal (process-contact client :service) path) (equal (process-contact peer :service) path)
          (equal (process-contact server :local) path) (equal (process-contact peer :local) path)
          (equal (process-contact client :remote) path)
          (stringp anonymous) (not (multibyte-string-p anonymous))
          (equal anonymous (process-contact peer :remote))
          (equal (string-to-list anonymous) (make-list (length anonymous) 0))
          (eq (process-contact peer :family) 'local)
          (null (process-contact peer :server)))))

(defun qa220-independent (server _client peer)
  (let ((contact (process-contact peer t)) (coding (process-coding-system peer)))
    (setcar (cdr (memq :coding contact)) 'changed)
    (list (eq (process-contact server :coding) 'binary) (eq (process-contact peer :coding) 'changed)
          (equal coding (process-coding-system peer)) (eq contact (process-contact peer t)))))

(qa (qa220-run 'ipv4 "127.0.0.1" nil
               (lambda (_server _client peer)
                 (list (stringp (car (process-contact peer))) (integerp (cadr (process-contact peer)))
                       (vectorp (process-contact peer :remote)) (vectorp (process-contact peer :local)))))
    '(t t t t))
(qa (qa220-run 'ipv4 "localhost" nil
               (lambda (_server client _peer) (qa220-ip (process-contact client :remote)))) '(127 0 0 1))
(qa (qa220-run 'ipv4 "127.0.0.1" nil #'qa220-inet)
    (qa220-expected "127.0.0.1" "127.0.0.1" 'ipv4 '(127 0 0 1) '(127 0 0 1)))
(qa (qa220-run 'ipv4 "localhost" nil #'qa220-inet)
    (qa220-expected "localhost" "127.0.0.1" 'ipv4 '(127 0 0 1) '(127 0 0 1)))
(qa (qa220-run 'ipv4 "localhost" t #'qa220-inet)
    (qa220-expected "localhost" "127.0.0.1" 'ipv4 '(127 0 0 1) '(127 0 0 1)))
(qa (qa220-run 'ipv4 "127.0.0.1" t #'qa220-inet)
    (qa220-expected "127.0.0.1" "127.0.0.1" 'ipv4 '(127 0 0 1) '(127 0 0 1)))
(qa (qa220-run 'ipv4 "127.0.0.1" nil #'qa220-inet t)
    (qa220-expected "127.0.0.1" "127.0.0.1" 'ipv4 '(0 0 0 0) '(127 0 0 1)))
(qa (qa220-run 'local nil nil #'qa220-local) '(t t t t t t t t t t t t t t))
(qa (qa220-run 'local nil nil #'qa220-local nil t) '(t t t t t t t t t t t t t t))
(qa (qa220-run 'ipv4 "localhost" nil #'qa220-inet nil nil t)
    (qa220-expected "localhost" "127.0.0.1" 'ipv4 '(127 0 0 1) '(127 0 0 1)))
(qa (qa220-run 'local nil nil #'qa220-local nil nil t) '(t t t t t t t t t t t t t t))
(qa (qa220-run 'ipv4 "127.0.0.1" nil #'qa220-independent) '(t t t t))
(qa (qa220-run 'local nil nil #'qa220-independent) '(t t t t))

;; Explicit local socket addresses bypass the otherwise unused family, host,
;; and service arguments on both server and client creation.
(qa
 (let* ((directory (make-temp-file "/tmp/qa220-explicit-" t))
        (path (expand-file-name "socket" directory))
        (qa220-peer nil) server client)
   (unwind-protect
       (progn
         (setq server
               (make-network-process
                :name "qa220-explicit-server" :local path
                :family (make-symbol "unsupported-family") :host 42 :service 42
                :server t :noquery t :filter #'qa220-filter :sentinel #'ignore
                :log #'qa220-log))
         (setq client
               (make-network-process
                :name "qa220-explicit-client" :remote path
                :family (make-symbol "unsupported-family") :host 42 :service 42
                :nowait t :noquery t :filter #'ignore :sentinel #'ignore))
         (qa (process-status client) 'connect)
         (process-send-string client "explicit-local")
         (let ((deadline (+ (float-time) 3)))
           (while (and (or (not qa220-peer)
                           (not (equal (process-get qa220-peer 'text) "explicit-local")))
                       (< (float-time) deadline))
             (accept-process-output nil 0.01)))
         (list (process-status server) (process-status client)
               (processp qa220-peer)
               (equal (process-contact server :local) path)
               (equal (process-contact client :remote) path)
               (process-get qa220-peer 'text)))
     (when client (delete-process client))
     (when (processp qa220-peer) (delete-process qa220-peer))
     (when server (delete-process server))
     (when (file-exists-p path) (delete-file path))
     (delete-directory directory)))
 '(listen open t t t "explicit-local"))

(qa-lex
 (let ((directory (make-temp-file "/tmp/qa220-family-" t)))
   (unwind-protect
       (mapcar
        (lambda (type)
          (let* ((path (expand-file-name "socket" directory))
                 (p (make-network-process :name "qa-local-family" :type type :family 'local
                                          :host 'local :service path :server t :noquery t
                                          :sentinel #'ignore)))
            (unwind-protect
                (list (process-contact p :host) (process-status p))
              (delete-process p)
              (when (file-exists-p path) (delete-file path)))))
        '(nil datagram))
     (delete-directory directory)))
 '((nil listen) (nil open)))

(qa-err-data
 (make-network-process :name "qa-invalid-local-host" :family 'local :host 42
                       :type 'datagram :service "/tmp/unused")
 'wrong-type-argument '(stringp 42))
(qa-err-data
 (make-network-process :name "qa-unsupported-family" :family 'unix :service "/tmp/unused")
 'error '("Unknown address family"))
(qa-err-data
 (make-network-process :name "qa-long-local-service" :family 'local :type 'datagram
                       :service (concat "/tmp/" (make-string 128 ?x)))
 'error '("Service name too long"))

(defun qa220-explicit-ip-service (address &rest options)
  (let ((server (apply #'make-network-process
                       :name "qa-explicit-ip-service" :local address
                       :server t :noquery t :sentinel #'ignore options)))
    (unwind-protect
        (let ((port (process-contact server :service))
              (local (process-contact server :local)))
          (list (and (integerp port) (> port 0) (= port (qa220-port local)))
                local))
      (delete-process server))))

(qa (car (qa220-explicit-ip-service [127 0 0 1 0])) t)
(qa (car (qa220-explicit-ip-service [127 0 0 1 0] :service "unused")) t)
(qa-lex
 (let ((assigned (cadr (qa220-explicit-ip-service [127 0 0 1 0]))))
   (equal (qa220-explicit-ip-service assigned :service "unused")
          (list t assigned)))
 t)

(defvar qa220-v6-host (if (= (byteorder) 108) "0:0:0:0:0:0:0:100" "0:0:0:0:0:0:0:1"))
(let ((probe (condition-case nil
                 (make-network-process :name "qa220-v6-probe" :family 'ipv6 :host "::1" :server t
                                       :service 0 :noquery t :sentinel #'ignore :filter #'ignore)
               (file-error nil))))
  (if probe
      (progn
        (delete-process probe)
        (qa (car (qa220-explicit-ip-service [0 0 0 0 0 0 0 1 0])) t)
        (qa (qa220-run 'ipv6 "::1" nil #'qa220-inet)
            (qa220-expected "::1" qa220-v6-host 'ipv6 '(0 0 0 0 0 0 0 1) '(0 0 0 0 0 0 0 1)))
        (qa (qa220-run 'ipv6 "localhost" nil #'qa220-inet)
            (qa220-expected "localhost" qa220-v6-host 'ipv6 '(0 0 0 0 0 0 0 1) '(0 0 0 0 0 0 0 1)))
        (qa (qa220-run 'ipv6 "localhost" t #'qa220-inet)
            (qa220-expected "localhost" qa220-v6-host 'ipv6 '(0 0 0 0 0 0 0 1) '(0 0 0 0 0 0 0 1)))
        (qa (qa220-run 'ipv6 "::1" t #'qa220-inet)
            (qa220-expected "::1" qa220-v6-host 'ipv6 '(0 0 0 0 0 0 0 1) '(0 0 0 0 0 0 0 1)))
        (qa (qa220-run 'ipv6 "::1" nil #'qa220-inet t)
            (qa220-expected "::1" qa220-v6-host 'ipv6 '(0 0 0 0 0 0 0 0) '(0 0 0 0 0 0 0 1)))
        (qa (qa220-run 'ipv6 "::1" nil #'qa220-independent) '(t t t t)))
    (princ "SKIP qa220 IPv6: loopback unavailable\n")))
(qa (let* ((directory (make-temp-file "/tmp/qa220link-" t))
           (path (expand-file-name "socket" directory)) (alias (expand-file-name "alias" directory))
           server client)
      (unwind-protect
          (progn
            (setq server (make-network-process :name "qa220-link-server" :family 'local :service path :server t
                                               :noquery t :sentinel #'ignore :filter #'ignore))
            (make-symbolic-link path alias)
            (setq client (make-network-process :name "qa220-link-client" :family 'local :service alias
                                               :noquery t :sentinel #'ignore :filter #'ignore))
            (list (equal (process-contact client :service) alias) (equal (process-contact client :remote) alias)
                  (equal (process-contact client :remote) path)))
        (when client (delete-process client)) (when server (delete-process server))
        (when (file-symlink-p alias) (delete-file alias)) (when (file-exists-p path) (delete-file path))
        (delete-directory directory)))
    '(t t nil))
(qa-lex
 (mapcar
  (lambda (case)
    (let* ((family (nth 0 case))
           (host (nth 1 case))
           (type (nth 2 case))
           (process (make-network-process :name "qa-local-host" :server t
                                          :family family :host host :type type
                                          :service t :sentinel #'ignore)))
      (unwind-protect
          (let ((address (process-contact process :local)))
            (list (process-contact process :host) (substring address 0 -1)))
        (delete-process process))))
  '((ipv4 local nil) (ipv4 local datagram)
    (ipv6 nil nil) (ipv6 local nil) (ipv6 local datagram)))
 '((local [127 0 0 1]) (local [127 0 0 1])
   (nil [0 0 0 0 0 0 0 1]) (local [0 0 0 0 0 0 0 1])
   (local [0 0 0 0 0 0 0 1])))

(qa-err-data
 (make-network-process :name "qa-invalid-host" :server t :family 'ipv4 :host 42 :service t)
 'wrong-type-argument '(stringp 42))
(qa-err-data
 (make-network-process :name "qa-invalid-host" :server t :family 'ipv4 :host 'localhost :service t)
 'wrong-type-argument '(stringp localhost))

(when (eq system-type 'darwin)
  (qa-lex
   (let* ((server (make-network-process :name "qa-empty-host" :host "" :family 'ipv4
                                            :service t :server t :noquery t :sentinel #'ignore))
          (service (number-to-string (process-contact server :service)))
          client)
     (unwind-protect
         (progn
           (setq client (make-network-process :name "qa-string-service" :host "127.0.0.1"
                                              :service service :noquery t :sentinel #'ignore))
           (list (substring (process-contact server :local) 0 -1)
                 (equal (process-contact client :service) service)
                 (equal (process-contact client :remote) (process-contact server :local))))
       (when client (delete-process client))
       (delete-process server)))
   '([127 0 0 1] t t)))

(qa-lex
 (let ((process (make-network-process :name "qa-udp-zero-service" :type 'datagram
                                      :host "127.0.0.1" :service t :noquery t)))
   (unwind-protect
       (list (process-contact process :service) (process-contact process :remote))
     (delete-process process)))
 '(t [127 0 0 1 0]))

(when (eq system-type 'darwin)
  (qa-lex
   (let ((process (make-network-process :name "qa-mapped-address" :type 'datagram
                                        :family 'ipv6 :host "127.0.0.1" :service 0 :noquery t)))
     (unwind-protect
         (process-contact process :remote)
       (delete-process process)))
   [0 0 0 0 0 65535 32512 1 0])
  (qa-err-data
   (make-network-process :name "qa-mismatched-family" :family 'ipv4 :host "::1"
                         :service 0 :server t)
   'error '("::1/0 nodename nor servname provided, or not known"))
  (qa-lex
   (let ((process (make-network-process :name "qa-named-service" :type 'datagram
                                        :family 'ipv4 :host 'local :service "syslog"
                                        :sentinel #'ignore)))
     (unwind-protect
         (list (process-contact process :service)
               (process-datagram-address process))
       (delete-process process)))
   '("syslog" [127 0 0 1 514]))
  (qa-lex
   (mapcar
    (lambda (service)
      (let (process)
        (unwind-protect
            (condition-case err
                (setq process
                      (make-network-process :name "qa-invalid-service" :type 'datagram
                                            :family 'ipv4 :host 'local :service service
                                            :sentinel #'ignore))
              (error (car err)))
          (when process (delete-process process)))))
    '(-1 65536 "65537" "qa-unknown-service"))
   '(error error error error)))
(qa-lex
 (let ((before (process-list)) server client datagram)
   (unwind-protect
       (progn
         (setq server (make-network-process :name "qa-socket-option-server" :server t
                                            :host "127.0.0.1" :service t :sentinel #'ignore))
         (setq client (make-network-process :name "qa-socket-option-client" :host "127.0.0.1"
                                            :service (process-contact server :service)
                                            :nowait t :sentinel #'ignore))
         (setq datagram (make-network-process :name "qa-socket-option-datagram" :type 'datagram
                                              :host "127.0.0.1" :service 9 :sentinel #'ignore))
         (list (set-network-process-option client :keepalive 7)
               (process-contact client :keepalive)
               (process-status client)
               (set-network-process-option client :nodelay t)
               (set-network-process-option client :keepalive nil)
               (process-contact client :keepalive)
               (set-network-process-option client :qa-unknown t t)
               (condition-case err (set-network-process-option client :qa-unknown t)
                 (error err))
               (set-network-process-option datagram :broadcast t)
               (condition-case err (set-network-process-option datagram :nodelay t t)
                 (file-error (list (car err) (nth 1 err) (nth 3 err) (nth 4 err))))
               (process-contact datagram :nodelay)))
     (dolist (process (process-list))
       (unless (memq process before) (delete-process process)))))
 '(t 7 connect t t nil nil (error "Unknown or unsupported option")
     t (file-error "Cannot set network option" :nodelay t) nil))

(princ (qa--done)) (terpri)
