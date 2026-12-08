;; Charset / ucs / char utilities — GNU 31.1 pins (verified).
;;
;; GNU truths pinned:
;;   - charsetp works on unicode/iso-8859-1.
;;   - charsetp-list is NOT a fn.
;;   - charset-after returns the charset of the char at point.
;;   - find-charset-string returns a charset list for the string's chars.
;;   - ucs-normalize-* (NFC/NFD/NFKC/NFKD) are not in 31.1 batch — they
;;     live in ucs-normalize.el which is not preloaded.
;;   - ucs-normalize-string is bound (it's in the dump).
;;   - encode-char/decode-char roundtrip between charsets.
;;   - char-width/string-width/truncate-string-to-width use char-width-table.
;;   - charset-id-internal / charset-ordinal-pos are NOT fns.
;;   - charset-map / clear-charset-maps are NOT fns.

;; == charsetp / charset-after ==
(qa (charsetp 'unicode) t)
(qa (charsetp 'iso-8859-1) t)
(qa (charsetp 'no-such) nil)
(qa (fboundp 'charsetp-list) nil)
(with-temp-buffer
  (insert "abc")
  (goto-char 1)
  (qa (charset-after) 'ascii))

;; == charset fn surface ==
(qa (fboundp 'find-charset-region) t)
(qa (fboundp 'charset-id) nil)
(qa (fboundp 'charset-ordinal-pos) nil)
(qa (fboundp 'charset-id-internal) t)
(qa (fboundp 'charset-plist) t)
(qa (fboundp 'charset-priority-list) t)
(qa (fboundp 'set-charset-priority) t)
(qa (fboundp 'charset-chars) t)
(qa (fboundp 'charset-dimension) t)
(qa (fboundp 'charset-offset) nil)
(qa (fboundp 'map-charset-chars) t)
(qa (fboundp 'clear-charset-maps) t)
(qa (fboundp 'charset-map) nil)
(qa (fboundp 'load-charset) nil)
(qa (fboundp 'charset-from-name) nil)
;; == find-charset-string ==
(qa (equal (find-charset-string "abc") '(ascii)) t)
;; The default priority can select different Unicode charsets by locale.
(qa (find-charset-string "abc 日本語") (list 'ascii (char-charset ?日)))

;; == char-width / string-width ==
(qa (char-width ?a) 1)
(qa (char-width ?日) 2)
(qa (string-width "abc") 3)
(qa (string-width "日本") 4)
(qa (truncate-string-to-width "abcdef" 4) "abcd")
(qa (truncate-string-to-width "abc" 10) "abc")
;; string-width with ignored newlines

;; newlines don't count toward width
(qa (string-width "a\nb") 2)
(qa (fboundp 'ucs-normalize-NFC) nil)
(qa (fboundp 'ucs-normalize-NFD) nil)
(qa (fboundp 'ucs-normalize-NFKC) nil)
(qa (fboundp 'ucs-normalize-NFKD) nil)
(qa (fboundp 'ucs-normalize-string) t)

;; == encode/decode-char ==
(qa (encode-char ?a 'ascii) 97)
(qa (encode-char ?a 'unicode) 97)
(qa (decode-char 'ascii 97) 97)
(qa (decode-char 'unicode 97) 97)
;; out-of-range → nil
(qa (decode-char 'ascii 256) nil)

;; == char-to-string / string-to-char ==
(qa (char-to-string ?a) "a")
(qa (char-to-string ?日) "日")
(qa (string-to-char "a") 97)
(qa (string-to-char "abc") 97)

;; == charset-plist returns a plist ==
(qa (listp (charset-plist 'unicode)) t)

;; == charset-priority-list is a list ==
(qa (listp (charset-priority-list)) t)
(qa (if (memq 'unicode (charset-priority-list)) t nil) t)

;; == GNU charset.c semantics (31.1, locale-independent forms) ==
;; ASCII chars are hardwired to charset `ascii' (CHAR_CHARSET macro):
;; they never reach the ordered-list walk, so even higher-priority
;; JIS/Latin charsets don't claim them.
(qa (char-charset 97) 'ascii)
(qa (char-charset 0) 'ascii)
(qa (char-charset 9) 'ascii)
;; …but a restrictive list does see them.
(qa (char-charset 97 '(latin-jisx0201 ascii)) 'latin-jisx0201)
(qa (char-charset 97 '(ascii latin-jisx0201)) 'ascii)
;; Coding-system restriction uses its :charset-list.
(qa (char-charset 97 'iso-8859-1) 'iso-8859-1)
(qa (char-charset 12354 'iso-2022-jp) 'japanese-jisx0208)
;; Internal codes above Unicode: gb2312's :code-offset range claims
;; #x110000; emacs covers through MAX_5_BYTE_CHAR; eight-bit above.
(qa (char-charset #x110000) 'chinese-gb2312)
(qa (char-charset #x3FFF7F) 'emacs)
(qa (char-charset #x3FFF80) 'eight-bit)
(qa (char-charset #x3FFFFF) 'eight-bit)
;; out-of-range → wrong-type-argument characterp
(qa (condition-case e (char-charset -1) (error (car e))) 'wrong-type-argument)
(qa (condition-case e (char-charset #x400000) (error (car e))) 'wrong-type-argument)

;; == decode-char ==
(qa (decode-char 'unicode 65.0) 65)          ; integral float accepted
(qa (condition-case e (decode-char 'unicode -1) (error (car e))) 'error)
(qa (decode-char 'japanese-jisx0208 '(36 34)) nil)  ; cons packing, unmapped
(qa (decode-char 'emacs #x3FFF80) nil)       ; emacs max = MAX_5_BYTE_CHAR
(qa (decode-char 'eight-bit #x80) 4194176)
(qa (decode-char 'eight-bit #x7F) nil)
;; non-integer arg → error "Not an in-range…"
(qa (condition-case e (decode-char 'unicode "65") (error (car e))) 'error)
(qa (condition-case e (decode-char 'japanese-jisx0208 '(36)) (error (car e))) 'error)

;; == encode-char ==
(qa (encode-char #x3FFF80 'eight-bit) #x80)
(qa (encode-char #x3FFF7F 'eight-bit) nil)
(qa (encode-char #x3FFF80 'emacs) nil)       ; eight-bit not in emacs
(qa (encode-char #x110000 'unicode) nil)
(qa (condition-case e (encode-char 97 'bogus) (error (car e))) 'wrong-type-argument)

;; == make-char ==
(qa (make-char 'ascii) 0)
(qa (make-char 'ascii 0) 0)
(qa (make-char 'ascii 255) 127)              ; iso-final masks to 7 bits
(qa (make-char 'ascii 128) 0)
(qa (make-char 'unicode 1 246 0) #x1F600)
(qa (make-char 'unicode 16 255 255) #x10FFFF)
(qa (make-char 'katakana-jisx0201 65) 65409) ; halfwidth katakana A
(qa (make-char 'japanese-jisx0208 36 34) 12354)
(qa (condition-case e (make-char 'unicode 65) (error (car e))) 'error)
(qa (condition-case e (make-char 'unicode 17 0 0) (error (car e))) 'error)
(qa (condition-case e (make-char 'iso-8859-1 256) (error (car e))) 'args-out-of-range)
(qa (condition-case e (make-char 'ascii -1) (error (car e))) 'wrong-type-argument)
(qa (condition-case e (make-char 'bogus 65) (error (car e))) 'wrong-type-argument)

;; == split-char ==
(qa (split-char 97) '(ascii 97))
(qa (split-char #x3FFF80) '(eight-bit 128))
(qa (split-char #x3FFFFF) '(eight-bit 255))
(qa (split-char #x10FFFF) '(unicode 16 255 255))
(qa (split-char #x110000) '(chinese-gb2312 33 33))
(qa (condition-case e (split-char -1) (error (car e))) 'wrong-type-argument)

;; == char-width (GNU default char-width-table) ==
(qa (char-width 9) 8)                        ; TAB = tab-width
(qa (char-width 10) 0)                       ; newline width 0
(qa (char-width #x80) 4)                     ; ISO control
(qa (char-width #x9F) 4)
(qa (char-width #xD800) 1)                   ; lone surrogate
(qa (char-width #x3FFF80) 4)                 ; eight-bit
(qa (char-width #x3FFFFF) 4)
(qa (char-width #x110000) 1)                 ; private mule char
(qa (condition-case e (char-width -1) (error (car e))) 'wrong-type-argument)
(qa (condition-case e (char-width #x400000) (error (car e))) 'wrong-type-argument)

;; == string-width bounds ==
(qa (string-width "abcdef" -1) 1)            ; negative counts from end
(qa (condition-case e (string-width "abcdef" 0 99) (error (car e))) 'args-out-of-range)
(qa (condition-case e (string-width "abcdef" 9) (error (car e))) 'args-out-of-range)
(qa (condition-case e (string-width nil) (error (car e))) 'wrong-type-argument)

;; == charset attribute plists (GNU synthesized values) ==
(qa (get-charset-property 'unicode :dimension) 3)
(qa (equal (get-charset-property 'unicode :code-space) [0 255 0 255 0 16 0 0]) t)
(qa (get-charset-property 'eight-bit :code-offset) 4194176)
(qa (get-charset-property 'ascii :iso-final-char) 66)
(qa (get-charset-property 'ascii :emacs-mule-id) 0)
(qa (get-charset-property 'emacs :dimension) 3)
(qa (condition-case e (charset-plist 'bogus) (error (car e))) 'wrong-type-argument)

;; Charset metadata belongs to the symbol object, even when an uninterned
;; and re-interned symbol has the same printed name.
(let* ((name "qa-charset-uninterned-redefine")
       (alias-name (concat name "-alias"))
       (original (intern name))
       (alias (intern alias-name)))
  (unwind-protect
      (progn
        (define-charset original "original" :code-space [0 255] :code-offset 0)
        (unintern original nil)
        (let ((replacement (intern name)))
          (define-charset replacement "replacement"
            :code-space [0 255] :code-offset 1000)
          (qa (list (charsetp original) (charsetp replacement)) '(t t))
          (qa (list (get-charset-property original :code-offset)
                    (get-charset-property replacement :code-offset))
              '(0 1000))
          (qa (list (make-char original 65) (make-char replacement 65))
              '(65 1065))
          (let ((subset (intern (concat name "-subset")))
                (superset (intern (concat name "-superset"))))
            (define-charset subset "subset" :code-space [0 255]
              :subset (list replacement 0 255 0))
            (define-charset superset "superset" :code-space [0 255]
              :superset (list replacement))
            (qa (list (make-char subset 65)
                      (decode-char subset 65)
                      (encode-char 1065 subset))
                '(1065 1065 65))
            (let ((ranges nil))
              (map-charset-chars (lambda (range _arg) (push range ranges)) subset)
              (qa ranges '((1000 . 1255))))
            (qa (list (make-char superset 65)
                      (decode-char superset 65)
                      (encode-char 1065 superset))
                '(1065 1065 65)))
          (qa (- (charset-id-internal replacement)
                 (charset-id-internal original))
              1)
          (qa (eq (char-charset 1065 (list replacement)) replacement) t)
          (qa (char-charset 1065 (list original)) nil)
          (qa (list (encode-char 1065 replacement)
                    (decode-char replacement 65))
              '(65 1065))
          (put-charset-property replacement :docstring "replacement only")
          (qa (get-charset-property original :docstring) "original")
          (qa (get-charset-property replacement :docstring) "replacement only")
          (set-charset-plist
           replacement
           (plist-put (charset-plist replacement) :docstring "set only"))
          (qa (get-charset-property original :docstring) "original")
          (qa (get-charset-property replacement :docstring) "set only")
          (define-charset-alias alias replacement)
          (qa (list (charsetp alias)
                    (get-charset-property alias :code-offset)
                    (decode-char alias 65)
                    (encode-char 1065 alias))
              '(t 1000 1065 65))
          (let* ((order (charset-priority-list))
                 (old-tail (memq original order))
                 (new-tail (memq replacement order)))
            (qa (and old-tail
                     new-tail
                     (eq (car old-tail) original)
                     (eq (cadr old-tail) replacement)
                     (= (length old-tail) (1+ (length new-tail))))
                t))
          (set-charset-priority replacement original)
          (qa (let ((order (charset-priority-list)))
                (and (eq (car order) replacement)
                     (eq (cadr order) original)))
              t)
          (qa (eq (char-charset 1065) replacement) t)
          (qa (split-char 1065) (list replacement 65))
          ;; Redefining the same symbol updates its descriptor. De-unifying
          ;; then restores the ordinary code-offset mapping.
          (define-charset original "unifiable" :code-space [0 255]
            :code-offset #x110000 :unify-map [0 65])
          (unify-charset original)
          (qa (decode-char original 0) 65)
          (unify-charset original nil t)
          (qa (decode-char original 0) #x110000))
        (let* ((mapped-name (concat name "-mapped"))
               (mapped-original (intern mapped-name)))
          (define-charset mapped-original "mapped original"
            :code-space [0 255] :map [0 65])
          (unintern mapped-original nil)
          (let ((mapped-replacement (intern mapped-name)))
            (define-charset mapped-replacement "mapped replacement"
              :code-space [0 255] :map [0 66])
            (qa (list (decode-char mapped-original 0)
                      (decode-char mapped-replacement 0))
                '(65 66))
            (qa (list (encode-char 65 mapped-original)
                      (encode-char 66 mapped-replacement))
                '(0 0)))
          (unintern mapped-name nil)))
        (let* ((iso-name (concat name "-iso"))
               (iso-original (intern iso-name))
               (first-final (get-unused-iso-final-char 1 94)))
          (define-charset iso-original "iso original"
            :code-space [33 126] :code-offset 0 :iso-final-char first-final)
          (unintern iso-original nil)
          (let* ((iso-replacement (intern iso-name))
                 (second-final (get-unused-iso-final-char 1 94)))
            (define-charset iso-replacement "iso replacement"
              :code-space [33 126] :code-offset 1000 :iso-final-char second-final)
            (qa (list (eq (iso-charset 1 94 first-final) iso-original)
                      (eq (iso-charset 1 94 second-final) iso-replacement))
                '(t t)))
          (unintern iso-name nil))
    (unintern name nil)
    (unintern alias-name nil)))

;; Each charset loads its map from the search path in effect on first use.
(qa (let* ((root (make-temp-file "qa-charset-map-" t))
           (a (expand-file-name "A" root))
           (b (expand-file-name "B" root))
           (charset-map-path (list a)))
      (unwind-protect
          (progn
            (make-directory a)
            (make-directory b)
            (with-temp-file (expand-file-name "qa-map.map" a) (insert "0x00 0x3042\n"))
            (with-temp-file (expand-file-name "qa-map.map" b) (insert "0x00 0x3044\n"))
            (define-charset 'qa-map-first "first" :code-space [0 255] :map "qa-map")
            (let ((original (decode-char 'qa-map-first 0))
                  (charset-map-path (list b)))
              (define-charset 'qa-map-next "second" :code-space [0 255] :map "qa-map")
              (list original (decode-char 'qa-map-next 0) (decode-char 'qa-map-first 0)
                    (encode-char ?い 'qa-map-next)
                    (progn
                      (define-charset 'qa-map-first "redefined" :code-space [0 255] :map "qa-map")
                      (decode-char 'qa-map-first 0)))))
        (delete-directory root t)))
    '(?あ ?い ?あ 0 ?い))

;; The language tables and Quail candidates retain GNU character codes
;; above the Unicode range in both source and compiled startup.
(qa (aref composition-function-table #x1a01ca) 'ethio-composition-function)
(qa (string-to-list (cdr (assoc "སྨ" tibetan-precomposition-rule-alist))) '(#x1901b0))
(load "quail/Punct-b5" nil t)
(quail-select-package "chinese-punct-b5")
(qa (mapcar #'string-to-list (cdr (car (quail-lookup-key "0"))))
    '((#xff10) (#x13020a) (#x130214) (#x13021e) (#x2169) (#x13014b)))
(load "quail/quick-cns" nil t)
(quail-select-package "chinese-cns-quick")
(qa (mapcar #'string-to-list (cdr (car (quail-lookup-key "z|"))))
    '((#xfe31) (#xfe32) (#x114019) (#xff5c)))

;; Updating a writable LEIM tree should skip absent quail/ subdirectories
;; and still register packages from the remaining directories.
(when qa--remacs
  (qa (let* ((root (make-temp-file "qa-leim-" t))
             (packages (expand-file-name "packages" root))
             (source (expand-file-name "quail/qa-input.el" packages)))
        (unwind-protect
            (progn
              (make-directory (file-name-directory source) t)
              (with-temp-file source
                (insert "(quail-define-package \"qa-input\" \"Japanese\" \"Q\" nil \"test\")\n"))
              (update-leim-list-file root packages)
              (with-temp-buffer
                (insert-file-contents (expand-file-name leim-list-file-name root))
                (and (search-forward "\"qa-input\"" nil t) t)))
          (delete-directory root t)))
      t))

(princ (qa--done))
