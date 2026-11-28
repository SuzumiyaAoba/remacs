;;; ind-util.el --- Transliteration and Misc. Tools for Indian Languages -*- coding: utf-8-emacs; lexical-binding: t; -*-

;; Copyright (C) 2001-2026 Free Software Foundation, Inc.

;; Keywords: multilingual, Indian, Devanagari

;; This file is part of GNU Emacs.

;; GNU Emacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; GNU Emacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with GNU Emacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; This file provides conversion between UCS and various
;; transliteration schemes, such as ITRANS, kyoto-harvard and aiba
;; methods.  It also provides conversion between IS 13194 and UCS.
;; Finally, this program provides the compatibility support with
;; old implementation of Devanagari script.

;; Note: This file includes several codepoints outside of the Unicode
;; 0..#x10FFFF range, which are characters that were not unified into
;; Unicode.  Therefore, this file is encoded in utf-8-emacs, because
;; UTF-8 cannot encode such codepoints.  We include these codepoints
;; literally in the file to have them displayed by suitable fonts,
;; which makes maintenance easier.

;;; Code:

;;; Transliteration

;; The following provides the various transliteration schemes (such as
;; ITRANS, kyoto-harvard, and Aiba) of Indian scripts.  They are also
;; used in quail/indian.el for typing Indian script in Emacs.

(eval-and-compile

(defun indian-regexp-of-hashtbl-keys (hashtbl)
  "Return the regular expression of hash table keys."
  (let (keys)
    (maphash (lambda (key _val) (push key keys)) hashtbl)
    (regexp-opt keys)))

(defvar indian-dev-base-table
  '(
    (;; VOWELS  (18)
     (?अ nil) (?आ ?ा) (?इ ?ि) (?ई ?ी) (?उ ?ु) (?ऊ ?ू)
     (?ऋ ?ृ) (?ऌ ?ॢ) (?ऍ ?ॅ) (?ऎ ?ॆ) (?ए ?े) (?ऐ ?ै)
     (?ऑ ?ॉ) (?ऒ ?ॊ) (?ओ ?ो) (?औ ?ौ) (?ॠ ?ॄ) (?ॡ ?ॣ))
    (;; CONSONANTS (currently 42, including special cases)
     ?क ?ख ?ग ?घ ?ङ                  ;; GUTTRULS
     ?च ?छ ?ज ?झ ?ञ                  ;; PALATALS
     ?ट ?ठ ?ड ?ढ ?ण                  ;; CEREBRALS
     ?त ?थ ?द ?ध ?न ?ऩ              ;; DENTALS
     ?प ?फ ?ब ?भ ?म                  ;; LABIALS
     ?य ?र ?ऱ ?ल ?ळ ?ऴ ?व          ;; SEMIVOWELS
     ?श ?ष ?स ?ह                    ;; SIBILANTS
     ?क़ ?ख़ ?ग़ ?ज़ ?ड़ ?ढ़ ?फ़ ?य़      ;; NUKTAS
     "ज्ञ" "क्ष")
    (;; Misc Symbols (7)
     ?ँ ?ं ?ः ?ऽ ?् ?ॐ ?।)
    (;; Digits (10)
     ?० ?१ ?२ ?३ ?४ ?५ ?६ ?७ ?८ ?९)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "्र" "र्" "त्र" "श्र" "़")))

;; Punjabi is also known as Gurmukhi.
(defvar indian-pnj-base-table
  '(
    (;; VOWELS
     (?ਅ nil) (?ਆ ?ਾ) (?ਇ ?ਿ) (?ਈ ?ੀ) (?ਉ ?ੁ) (?ਊ ?ੂ)
     nil nil nil nil (?ਏ ?ੇ) (?ਐ ?ੈ)
     nil nil (?ਓ ?ੋ) (?ਔ ?ੌ) nil nil)
    (;; CONSONANTS
     ?ਕ ?ਖ ?ਗ ?ਘ ?ਙ                  ;; GUTTRULS
     ?ਚ ?ਛ ?ਜ ?ਝ ?ਞ                  ;; PALATALS
     ?ਟ ?ਠ ?ਡ ?ਢ ?ਣ                  ;; CEREBRALS
     ?ਤ ?ਥ ?ਦ ?ਧ ?ਨ nil              ;; DENTALS
     ?ਪ ?ਫ ?ਬ ?ਭ ?ਮ                  ;; LABIALS
     ?ਯ ?ਰ nil ?ਲ ?ਲ਼ nil ?ਵ          ;; SEMIVOWELS
     ?ਸ਼ nil ?ਸ ?ਹ                    ;; SIBILANTS
     nil ?ਖ਼ ?ਗ਼ ?ਜ਼ ?ੜ nil ?ਫ਼ nil      ;; NUKTAS
     "ਜ੍ਞ" nil)
    (;; Misc Symbols (7)
     nil ?ਂ nil nil ?੍ nil nil) ;; ek onkar, etc.
    (;; Digits
     ?੦ ?੧ ?੨ ?੩ ?੪ ?੫ ?੬ ?੭ ?੮ ?੯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "੍ਰ" "ਰ੍" "ਤ੍ਰ" "ਸ਼੍ਰ" "਼")))

(defvar indian-gjr-base-table
  '(
    (;; VOWELS
     (?અ nil) (?આ ?ા) (?ઇ ?િ) (?ઈ ?ી) (?ઉ ?ુ) (?ઊ ?ૂ)
     (?ઋ ?ૃ) nil (?ઍ ?ૅ) nil (?એ ?ે) (?ઐ ?ૈ)
     (?ઑ ?ૉ) nil (?ઓ ?ો) (?ઔ ?ૌ) (?ૠ ?ૄ) nil)
    (;; CONSONANTS
     ?ક ?ખ ?ગ ?ઘ ?ઙ                  ;; GUTTRULS
     ?ચ ?છ ?જ ?ઝ ?ઞ                  ;; PALATALS
     ?ટ ?ઠ ?ડ ?ઢ ?ણ                  ;; CEREBRALS
     ?ત ?થ ?દ ?ધ ?ન nil              ;; DENTALS
     ?પ ?ફ ?બ ?ભ ?મ                  ;; LABIALS
     ?ય ?ર nil ?લ ?ળ nil ?વ          ;; SEMIVOWELS
     ?શ ?ષ ?સ ?હ                    ;; SIBILANTS
     nil nil nil nil nil nil nil nil      ;; NUKTAS
     "જ્ઞ" "ક્ષ")
    (;; Misc Symbols (7)
     ?ઁ ?ં ?ઃ ?ઽ ?્ ?ૐ nil)
    (;; Digits
     ?૦ ?૧ ?૨ ?૩ ?૪ ?૫ ?૬ ?૭ ?૮ ?૯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "્ર" "ર્" "ત્ર" "શ્ર" "઼")))

(defvar indian-ori-base-table
  '(
    (;; VOWELS
     (?ଅ nil) (?ଆ ?ା) (?ଇ ?ି) (?ଈ ?ୀ) (?ଉ ?ୁ) (?ଊ ?ୂ)
     (?ଋ ?ୃ) (?ଌ nil) nil nil (?ଏ ?େ) (?ଐ ?ୈ)
     nil nil (?ଓ ?ୋ) (?ଔ ?ୌ) (?ୠ nil) (?ୡ nil))
    (;; CONSONANTS
     ?କ ?ଖ ?ଗ ?ଘ ?ଙ                  ;; GUTTRULS
     ?ଚ ?ଛ ?ଜ ?ଝ ?ଞ                  ;; PALATALS
     ?ଟ ?ଠ ?ଡ ?ଢ ?ଣ                  ;; CEREBRALS
     ?ତ ?ଥ ?ଦ ?ଧ ?ନ nil              ;; DENTALS
     ?ପ ?ଫ ?ବ ?ଭ ?ମ                  ;; LABIALS
     ?ଯ ?ର nil ?ଲ ?ଳ nil nil          ;; SEMIVOWELS
     ?ଶ ?ଷ ?ସ ?ହ                    ;; SIBILANTS
     nil nil nil nil ?ଡ଼ ?ଢ଼ nil ?ୟ      ;; NUKTAS
     "ଜ୍ଞ" "କ୍ଷ")
    (;; Misc Symbols
     ?ଁ ?ଂ ?ଃ ?ଽ ?୍ nil nil)
    (;; Digits
     ?୦ ?୧ ?୨ ?୩ ?୪ ?୫ ?୬ ?୭ ?୮ ?୯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "୍ର" "ର୍" "ତ୍ର" "ଶ୍ର" "଼")))

(defvar indian-bng-base-table
  '(
    (;; VOWELS
     (?অ nil) (?আ ?া) (?ই ?ি) (?ঈ ?ী) (?উ ?ু) (?ঊ ?ূ)
     (?ঋ ?ৃ) (?ঌ ?ৢ) nil nil (?এ ?ে) (?ঐ ?ৈ)
     nil nil (?ও ?ো) (?ঔ ?ৌ) (?ৠ ?ৄ) (?ৡ ?ৣ))
    (;; CONSONANTS
     ?ক ?খ ?গ ?ঘ ?ঙ                  ;; GUTTRULS
     ?চ ?ছ ?জ ?ঝ ?ঞ                  ;; PALATALS
     ?ট ?ঠ ?ড ?ঢ ?ণ                  ;; CEREBRALS
     ?ত ?থ ?দ ?ধ ?ন nil              ;; DENTALS
     ?প ?ফ ?ব ?ভ ?ম                  ;; LABIALS
     ?য ?র nil ?ল nil nil nil          ;; SEMIVOWELS
     ?শ ?ষ ?স ?হ                    ;; SIBILANTS
     nil nil nil nil ?ড় ?ঢ় nil ?য়      ;; NUKTAS
     "জ্ঞ" "ক্ষ")
    (;; Misc Symbols
     ?ঁ ?ং ?ঃ nil ?্ nil nil)
    (;; Digits
     ?০ ?১ ?২ ?৩ ?৪ ?৫ ?৬ ?৭ ?৮ ?৯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "্র" "র্" "ত্র" "শ্র" "়")))

(defvar indian-asm-base-table
  '(
    (;; VOWELS
     (?অ nil) (?আ ?া) (?ই ?ি) (?ঈ ?ী) (?উ ?ু) (?ঊ ?ূ)
     (?ঋ ?ৃ) (?ঌ ?ৢ) nil nil (?এ ?ে) (?ঐ ?ৈ)
     nil nil (?ও ?ো) (?ঔ ?ৌ) (?ৠ ?ৄ) (?ৡ ?ৣ))
    (;; CONSONANTS
     ?ক ?খ ?গ ?ঘ ?ঙ                  ;; GUTTRULS
     ?চ ?ছ ?জ ?ঝ ?ঞ                  ;; PALATALS
     ?ট ?ঠ ?ড ?ঢ ?ণ                  ;; CEREBRALS
     ?ত ?থ ?দ ?ধ ?ন nil              ;; DENTALS
     ?প ?ফ ?ব ?ভ ?ম                  ;; LABIALS
     ?য ?ৰ nil ?ল nil nil ?ৱ          ;; SEMIVOWELS
     ?শ ?ষ ?স ?হ                    ;; SIBILANTS
     nil nil nil nil ?ড় ?ঢ় nil ?য়      ;; NUKTAS
     "জ্ঞ" "ক্ষ")
    (;; Misc Symbols
     ?ঁ ?ং ?ঃ nil ?্ nil nil)
    (;; Digits
     ?০ ?১ ?২ ?৩ ?৪ ?৫ ?৬ ?৭ ?৮ ?৯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "্ৰ" "ৰ্" "ত্ৰ" "শ্ৰ" "়")))

(defvar indian-tlg-base-table
  '(
    (;; VOWELS
     (?అ nil) (?ఆ ?ా) (?ఇ ?ి) (?ఈ ?ీ) (?ఉ ?ు) (?ఊ ?ూ)
     (?ఋ ?ృ) (?ఌ nil) nil (?ఏ ?ే) (?ఎ ?ె) (?ఐ ?ై)
     nil (?ఓ ?ో) (?ఒ ?ొ) (?ఔ ?ౌ) (?ౠ ?ౄ) (?ౡ nil))
    (;; CONSONANTS
     ?క ?ఖ ?గ ?ఘ ?ఙ                  ;; GUTTRULS
     ?చ ?ఛ ?జ ?ఝ ?ఞ                  ;; PALATALS
     ?ట ?ఠ ?డ ?ఢ ?ణ                  ;; CEREBRALS
     ?త ?థ ?ద ?ధ ?న nil              ;; DENTALS
     ?ప ?ఫ ?బ ?భ ?మ                  ;; LABIALS
     ?య ?ర ?ఱ ?ల ?ళ nil ?వ          ;; SEMIVOWELS
     ?శ ?ష ?స ?హ                    ;; SIBILANTS
     nil nil nil nil nil nil nil nil      ;; NUKTAS
     "జ్ఞ" "క్ష")
    (;; Misc Symbols
     ?ఁ ?ం ?ః nil ?్ nil nil)
    (;; Digits
     ?౦ ?౧ ?౨ ?౩ ?౪ ?౫ ?౬ ?౭ ?౮ ?౯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "్ర" "ర్" "త్ర" "శ్ర" nil)))

(defvar indian-knd-base-table
  '(
    (;; VOWELS
     (?ಅ nil) (?ಆ ?ಾ) (?ಇ ?ಿ) (?ಈ ?ೀ) (?ಉ ?ು) (?ಊ ?ೂ)
     (?ಋ ?ೃ) (?ಌ nil) nil (?ಏ ?ೇ) (?ಎ ?ೆ) (?ಐ ?ೈ)
     nil (?ಓ ?ೋ) (?ಒ ?ೊ) (?ಔ ?ೌ) (?ೠ ?ೄ) (?ೡ nil))
    (;; CONSONANTS
     ?ಕ ?ಖ ?ಗ ?ಘ ?ಙ                  ;; GUTTRULS
     ?ಚ ?ಛ ?ಜ ?ಝ ?ಞ                  ;; PALATALS
     ?ಟ ?ಠ ?ಡ ?ಢ ?ಣ                  ;; CEREBRALS
     ?ತ ?ಥ ?ದ ?ಧ ?ನ nil              ;; DENTALS
     ?ಪ ?ಫ ?ಬ ?ಭ ?ಮ                  ;; LABIALS
     ?ಯ ?ರ ?ಱ ?ಲ ?ಳ nil ?ವ          ;; SEMIVOWELS
     ?ಶ ?ಷ ?ಸ ?ಹ                    ;; SIBILANTS
     nil nil nil nil nil nil ?ೞ nil      ;; NUKTAS
     "ಜ್ಞ" "ಕ್ಷ")
    (;; Misc Symbols
     nil ?ಂ ?ಃ nil ?್ nil nil)
    (;; Digits
     ?೦ ?೧ ?೨ ?೩ ?೪ ?೫ ?೬ ?೭ ?೮ ?೯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "್ರ" "ರ್" "ತ್ರ" "ಶ್ರ" nil)))

(defvar indian-mlm-base-table
  '(
    (;; VOWELS
     (?അ nil) (?ആ ?ാ) (?ഇ ?ി) (?ഈ ?ീ) (?ഉ ?ു) (?ഊ ?ൂ)
     (?ഋ ?ൃ) (?ഌ ?ൢ) (?ൡ ?ൣ) (?ഏ ?േ) (?എ ?െ) (?ഐ ?ൈ)
     nil (?ഒ ?ൊ) (?ഓ ?ോ) (?ഔ ?ൗ) (?് ?്) (?ൠ ?ൄ))
    (;; CONSONANTS
     ?ക ?ഖ ?ഗ ?ഘ ?ങ                  ;; GUTTRULS
     ?ച ?ഛ ?ജ ?ഝ ?ഞ                  ;; PALATALS
     ?ട ?ഠ ?ഡ ?ഢ ?ണ                  ;; CEREBRALS
     ?ത ?ഥ ?ദ ?ധ ?ന nil              ;; DENTALS
     ?പ ?ഫ ?ബ ?ഭ ?മ                  ;; LABIALS
     ?യ ?ര ?റ ?ല ?ള ?ഴ ?വ          ;; SEMIVOWELS
     ?ശ ?ഷ ?സ ?ഹ                    ;; SIBILANTS
     nil nil nil nil nil nil nil nil      ;; NUKTAS
     "ജ്ഞ" "ക്ഷ"
     "റ്റ" "ന്റ" "ത്ത" "ത്ഥ" "ഞ്ഞ" "ങ്ങ" "ന്ന"
     "ഞ്ച" "ന്ക" "ങ്ക" "ച്ച" "ച്ഛ" "ക്ക"
     "ബ്ബ" "ക്ക" "ഗ്ഗ" "ജ്ജ" "മ്മ" "പ്പ" "വ്വ" "ക്സ" "ശ്ശ")
    (;; Misc Symbols
     nil ?ം ?ഃ nil ?് nil nil)
    (;; Digits
     ?൦ ?൧ ?൨ ?൩ ?൪ ?൫ ?൬ ?൭ ?൮ ?൯)
    (;; Chillus
     "ണ്" ?ൺ "ന്" ?ൻ "ര്" ?ർ "ല്" ?ൽ "ള്" ?ൾ)))

(defvar indian-tml-base-table
  '(
    (;; VOWELS
     (?அ nil) (?ஆ ?ா) (?இ ?ி) (?ஈ ?ீ) (?உ ?ு) (?ஊ ?ூ)
     nil nil nil (?ஏ ?ே) (?எ ?ெ) (?ஐ ?ை)
     nil (?ஓ ?ோ) (?ஒ ?ொ) (?ஔ ?ௌ) nil nil)
    (;; CONSONANTS
     ?க nil nil nil ?ங                  ;; GUTTRULS
     ?ச nil ?ஜ nil ?ஞ                  ;; PALATALS
     ?ட nil nil nil ?ண                  ;; CEREBRALS
     ?த nil nil nil ?ந ?ன              ;; DENTALS
     ?ப nil nil nil ?ம                  ;; LABIALS
     ?ய ?ர ?ற ?ல ?ள ?ழ ?வ          ;; SEMIVOWELS
     ?ஶ ?ஷ ?ஸ ?ஹ                    ;; SIBILANTS
     nil nil nil nil nil nil nil nil      ;; NUKTAS
     "ஜ்ஞ" "க்ஷ" "க்‌ஷ")
    (;; Misc Symbols
     nil ?ஂ ?ஃ nil ?் ?ௐ nil)
    (;; Digits
     nil nil nil nil nil nil nil nil nil nil)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "்ர" "ர்" "த்ர" nil nil)))

(defvar indian-tml-base-digits-table
  '(
    (;; VOWELS
     (?அ nil) (?ஆ ?ா) (?இ ?ி) (?ஈ ?ீ) (?உ ?ு) (?ஊ ?ூ)
     nil nil nil (?ஏ ?ே) (?எ ?ெ) (?ஐ ?ை)
     nil (?ஓ ?ோ) (?ஒ ?ொ) (?ஔ ?ௌ) nil nil)
    (;; CONSONANTS
     ?க nil nil nil ?ங                  ;; GUTTRULS
     ?ச nil ?ஜ nil ?ஞ                  ;; PALATALS
     ?ட nil nil nil ?ண                  ;; CEREBRALS
     ?த nil nil nil ?ந ?ன              ;; DENTALS
     ?ப nil nil nil ?ம                  ;; LABIALS
     ?ய ?ர ?ற ?ல ?ள ?ழ ?வ          ;; SEMIVOWELS
     ?ஶ ?ஷ ?ஸ ?ஹ                    ;; SIBILANTS
     nil nil nil nil nil nil nil nil      ;; NUKTAS
     "ஜ்ஞ" "க்ஷ" "க்‌ஷ")
    (;; Misc Symbols
     nil ?ஂ ?ஃ nil ?் ?ௐ nil)
    (;; Digits
     ?௦ ?௧ ?௨ ?௩ ?௪ ?௫ ?௬ ?௭ ?௮ ?௯)
    (;; Inscript-extra (4)  (#, $, ^, *, ])
     "்ர" "ர்" "த்ர" nil nil)))

(defvar indian-base-table-to-language-alist
  '((indian-dev-base-table . "Devanagari")
    (indian-pnj-base-table . "Punjabi")
    (indian-ori-base-table . "Oriya")
    (indian-bng-base-table . "Bengali")
    (indian-asm-base-table . "Assamese")
    (indian-tlg-base-table . "Telugu")
    (indian-knd-base-table . "Kannada")
    (indian-mlm-base-table . "Malayalam")
    (indian-tml-base-table . "Tamil")))

(defvar indian-itrans-v5-table
  '(;; for encode/decode
    (;; vowels -- 18
     "a" ("aa" "A") "i" ("ii" "I") "u" ("uu" "U")
     ("RRi" "R^i" "RRu" "R^u") ("LLi" "L^i") (".c" "e.c") "E" "e" "ai"
     "o.c"  "O"   "o"   "au"  ("RRI" "R^I" "RRU" "R^U") ("LLI" "L^I"))
    (;; consonants -- 40
     "k"   "kh"  "g"   "gh"  ("~N" "N^")
     "ch" ("Ch" "chh") "j" "jh" ("~n" "JN")
     "T"   "Th"  "D"   "Dh"  "N"
     "t"   "th"  "d"   "dh"  "n"   "nh"
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   "rh"  "l"   ("L" "ld") nil  ("v" "w")
     "sh" ("Sh" "shh") "s" "h"
     "q" "K" "G" ("J" "z") ".D" ".Dh" "f" ("Y" "yh")
     ("GY" "dny") "x")
    (;; misc -- 7
     ".N" (".n" "M") "H" ".a" ".h" ("AUM" "OM") "..")))

(defvar indian-itrans-v5-table-for-tamil
  '(;; for encode/decode
    (;; vowels -- 18
     "a" ("aa" "A") "i" ("ii" "I") "u" ("uu" "U")
     ("RRi" "R^i") ("LLi" "L^i") (".c" "e.c") "E" "e" "ai"
     "o.c"  "O"   "o"   "au"  ("RRI" "R^I") ("LLI" "L^I"))
    (;; consonants -- 40
     "k"   "kh"  "g"   "gh"  ("~N" "N^")
     "ch" ("Ch" "chh") "j" "jh" ("~n" "JN")
     "T"   "Th"  "D"   "Dh"  "N"
     "t"   "th"  "d"   "dh"  "n"   "nh"
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   "rh"  "l"   ("L" "ld") ("J" "z")  ("v" "w")
     "sh" ("Sh" "shh") "s" "h"
     "q" "K" "G" nil ".D" ".Dh" "f" ("Y" "yh")
     ("GY" "dny") "x")
    (;; misc -- 7
     ".N" (".n" "M") "H" ".a" ".h" ("AUM" "OM") "..")))

(defvar indian-mlm-mozhi-table
  '(;; for encode/decode
    (;; vowels -- 18
     "a" ("aa" "A") "i" ("ii" "I") "u" ("uu" "U")
     "R" "Ll" "Lll" ("E" "ae") "e" "ai"
     nil  "o"   "O"   "au"  "~" "RR")
    (;; consonants -- 40
     ("k" "c")   "kh"  "g"   "gh"  "ng"
     "ch" ("Ch" "chh") "j" "jh" "nj"
     "T"   "Th"  "D"   "Dh"  "N"
     "th"  "thh" "d"   "dh"  "n"   nil
     "p"   ("ph" "f")  "b"   "bh"  "m"
     "y"   "r"   "rr"  "l"  "L" "zh" ("v" "w")
     ("S" "z") "sh" "s" "h"
     nil nil nil nil nil nil nil nil
     nil "X"
     ;; some of these are extra to Mozhi
     ("t" "tt") "nt" "tth" "tthh" "nnj" "nng" "nn"
     "nch" "nc" "nk" "cch" "cchh" "cc"
     "B" ("C" "K" "q") "G" "J" "M" "P" "V" "x" "Z")
    (;; misc -- 7
     nil nil "H")))

(defvar indian-kyoto-harvard-table
  '(;; for encode/decode
    (;; vowel
     "a"   ("A" "aa")  "i"   ("I" "ii")  "u"   ("U" "uu")
     "R"   ("L" "lR")  nil   nil   "e"   "ai"
     nil   nil   "o"   "au"  ("q" "RR" "Q")   ("E" "LL" "lRR"))
    (;; consonant
     "k"   "kh"  "g"   "gh"  "G"
     "c"   "ch"  "j"   "jh"  "J"
     "T"   "Th"  "D"   "Dh"  "N"
     "t"   "th"  "d"   "dh"  "n"   nil
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   nil   "l"   "L"   nil   "v"
     ("z" "Z")   "S"   "s"   "h"
     nil   nil   nil   nil   nil   nil   nil   nil
     nil   nil)
    (;; misc
     nil   "M"   "H"   "'"   nil   "." nil)))

(defvar indian-harvard-table
  '(;; for encode/decode
    (;; vowel
     "a"   ("A" "aa")  "i"   ("I" "ii")  "u"   ("U" "uu")
     "R"   ("L" "lR")  nil   nil   "e"   "ai"
     nil   nil   "o"   "au"  ("RR" "q" "Q")   ("LL" "E" "lRR"))
    (;; consonant
     "k"   "kh"  "g"   "gh"  "G"
     "c"   "ch"  "j"   "jh"  "J"
     "T"   "Th"  "D"   "Dh"  "N"
     "t"   "th"  "d"   "dh"  "n"   nil
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   nil   "l"   "L"   nil   "v"
     ("z" "Z")   "S"   "s"   "h"
     nil   nil   nil   nil   nil   nil   nil   nil
     nil   nil)
    (;; misc
     nil   "M"   "H"   "'"   nil   "." nil)))

(defvar indian-tokyo-table
  '(;; for encode/decode
    (;; vowel
     "a"   ("A" "aa")  "i"   ("I" "ii")  "u"   ("U" "uu")
     "R"   ("L" "lR")  nil   nil   "e"   "ai"
     nil   nil   "o"   "au"  ("Q" "RR" "q")   ("E" "LL" "lRR"))
    (;; consonant
     "k"   "kh"  "g"   "gh"  "G"
     "c"   "ch"  "j"   "jh"  "J"
     "T"   "Th"  "D"   "Dh"  "N"
     "t"   "th"  "d"   "dh"  "n"   nil
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   nil   "l"   "L"   nil   "v"
     ("Z" "z")   "S"   "s"   "h"
     nil   nil   nil   nil   nil   nil   nil   nil
     nil   nil)
    (;; misc
     nil   "M"   "H"   "'"   nil   "." nil)))

(defvar indian-aiba-table
  '(;; for encode/decode
    (;; vowel
     "a"   "aa"  "i"   "ii"  "u"   "uu"
     ".r"  ".l"   nil   nil  "e"   "ai"
     nil   nil   "o"   "au"  "~r"  "~l")
    (;; consonant
     "k"   "kh"  "g"   "gh"  "^n"
     "c"   "ch"  "j"   "jh"  "~n"
     ".t"  ".th" ".d"  ".dh" ".n"
     "t"   "th"  "d"   "dh"  "n"   nil
     "p"   "ph"  "b"   "bh"  "m"
     "y"   "r"   nil   "l"   nil  nil  "v"
     "^s"  ".s"  "s"   "h"
     nil   nil   nil   nil   nil   nil   nil   nil
     nil   nil)
    (;; misc
     nil   ".m"  ".h"  "'"   nil   "." nil)))

(defun combinatorial (head &rest tail)
  (if tail
      (apply 'append
	     (mapcar (lambda (y) (mapcar (lambda (x) (cons x y)) head))
		     (apply 'combinatorial tail)))
    (mapcar 'list head)))

(defun indian--puthash-char (char trans-char hashtbls)
  (let ((encode-hash (car hashtbls))  ;; char -> trans
	(decode-hash (cdr hashtbls))  ;; trans -> char
	)
    ;; char -- nil / char / string (/ list of vowel & matra)
    ;; trans-char -- nil / string / list of strings
    (when (and char trans-char)
      (if (stringp trans-char) (setq trans-char (list trans-char)))
      (if (characterp char) (setq char (char-to-string char)))
      (puthash char (car trans-char) encode-hash)
      (dolist (trans trans-char)
	 (puthash trans char decode-hash)))))

(defun indian--map (f l1 l2)
  (while l1
    (funcall f (pop l1) (pop l2))))

(defun indian--puthash-v (v trans-v hashtbls)
  (indian--map
   (lambda (v trans-v)
     (indian--puthash-char (car v) trans-v hashtbls))
   v trans-v))

(defun indian--puthash-c (c trans-c halant hashtbls)
  (indian--map
   (lambda (c trans-c)
     (if (characterp c) (setq c (char-to-string c)))
     (indian--puthash-char (concat c halant) trans-c hashtbls))
   c trans-c))

(defun indian--puthash-m (m trans-m hashtbls)
  (indian--map
   (lambda (m trans-m)
     (indian--puthash-char m trans-m hashtbls))
   m trans-m))

(defun indian--puthash-cv (c trans-c v trans-v hashtbls)
  (indian--map
   (lambda (c trans-c)
     (indian--map
      (lambda (v trans-v)
	(when (and c trans-c  v trans-v)
	  (if (characterp c) (setq c (char-to-string c)))
	  (setq v (if (characterp (cadr v)) (char-to-string (cadr v)) ""))
	  (if (stringp trans-c) (setq trans-c (list trans-c)))
	  (if (stringp trans-v) (setq trans-v (list trans-v)))
	  (indian--puthash-char
	   (concat c v)
	   (mapcar (lambda (x) (apply 'concat x))
		  (combinatorial trans-c trans-v))
	   hashtbls)))
      v trans-v))
   c trans-c))

(defun indian-make-hash (table trans-table)
  "Indian Transliteration Hash for decode/encode."
  (let* ((encode-hash (make-hash-table :test 'equal))
	 (decode-hash (make-hash-table :test 'equal))
	 (hashtbls (cons encode-hash decode-hash))
	 (vowels     (elt table 0))
	 (consonants (elt table 1))
	 (misc       (elt table 2))
	 (digits     (elt table 3))
	 (halant     (char-to-string (elt misc  4)))
	 (trans-vowels     (elt trans-table 0))
	 (trans-consonants (elt trans-table 1))
	 (trans-misc       (elt trans-table 2))
	 (trans-digits  '("0" "1" "2" "3" "4" "5" "6" "7" "8" "9")))
    (indian--puthash-v vowels trans-vowels hashtbls)
    (indian--puthash-c consonants trans-consonants halant hashtbls)
    (indian--puthash-cv consonants trans-consonants
			      vowels trans-vowels hashtbls)
    (indian--puthash-m misc trans-misc hashtbls)
    (indian--puthash-m digits trans-digits hashtbls)
    hashtbls))

(defvar indian-dev-itrans-v5-hash
  (indian-make-hash indian-dev-base-table
			  indian-itrans-v5-table))
(defvar indian-dev-kyoto-harvard-hash
  (indian-make-hash indian-dev-base-table
			  indian-kyoto-harvard-table))
(defvar indian-dev-aiba-hash
  (indian-make-hash indian-dev-base-table
			  indian-aiba-table))

(defvar indian-pnj-itrans-v5-hash
  (indian-make-hash indian-pnj-base-table
			  indian-itrans-v5-table))

(defvar indian-gjr-itrans-v5-hash
  (indian-make-hash indian-gjr-base-table
			  indian-itrans-v5-table))

(defvar indian-ori-itrans-v5-hash
  (indian-make-hash indian-ori-base-table
			  indian-itrans-v5-table))

(defvar indian-bng-itrans-v5-hash
  (indian-make-hash indian-bng-base-table
			  indian-itrans-v5-table))

(defvar indian-asm-itrans-v5-hash
  (indian-make-hash indian-asm-base-table
			  indian-itrans-v5-table))

(defvar indian-tlg-itrans-v5-hash
  (indian-make-hash indian-tlg-base-table
			  indian-itrans-v5-table))

(defvar indian-knd-itrans-v5-hash
  (indian-make-hash indian-knd-base-table
			  indian-itrans-v5-table))

(defvar indian-mlm-itrans-v5-hash
  (indian-make-hash indian-mlm-base-table
			  indian-itrans-v5-table))

(defvar indian-mlm-mozhi-hash
  (indian-make-hash indian-mlm-base-table
			  indian-mlm-mozhi-table))

(defvar indian-tml-itrans-v5-hash
  (indian-make-hash indian-tml-base-table
			  indian-itrans-v5-table-for-tamil))

(defvar indian-tml-itrans-digits-v5-hash
  (indian-make-hash indian-tml-base-digits-table
			  indian-itrans-v5-table-for-tamil))
)

(defmacro indian-translate-region (from to hashtable encode-p)
  `(save-excursion
     (save-restriction
       (let ((regexp ,(indian-regexp-of-hashtbl-keys
		       (if encode-p (car (eval hashtable))
			 (cdr (eval hashtable))))))
	 (narrow-to-region ,from ,to)
	 (goto-char (point-min))
	 (while (re-search-forward regexp nil t)
	   (let ((matchstr (gethash (match-string 0)
				    (if ,encode-p
					(car ,hashtable)
				      (cdr ,hashtable)))))
	     (if matchstr (replace-match matchstr))))))))

;;;

(defun indian-dev-itrans-v5-encode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-itrans-v5-hash t))

(defun indian-dev-itrans-v5-decode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-itrans-v5-hash nil))

(defun indian-dev-kyoto-harvard-encode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-kyoto-harvard-hash t))

(defun indian-dev-kyoto-harvard-decode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-kyoto-harvard-hash nil))

(defun indian-dev-aiba-encode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-aiba-hash t))

(defun indian-dev-aiba-decode-region (from to)
  (interactive "r")
  (indian-translate-region
   from to indian-dev-aiba-hash nil))




;;; IS 13194 utilities

;; The following provides conversion between IS 13194 (ISCII) and UCS.

(dlet
    ;;Unicode vs IS13194  ;; only Devanagari is supported now.
    ((ucs-devanagari-to-is13194-alist
      '((?\x0900 . "[U+0900]")
	(?\x0901 . "\x180000")
	(?\x0902 . "\x180001")
	(?\x0903 . "\x180002")
	(?\x0904 . "[U+0904]")
	(?\x0905 . "\x180003")
	(?\x0906 . "\x180004")
	(?\x0907 . "\x180005")
	(?\x0908 . "\x180006")
	(?\x0909 . "\x180007")
	(?\x090a . "\x180008")
	(?\x090b . "\x180009")
	(?\x090c . "\x180005\x180048")
	(?\x090d . "\x18000d")
	(?\x090e . "\x18000a")
	(?\x090f . "\x18000b")
	(?\x0910 . "\x18000c")
	(?\x0911 . "\x180011")
	(?\x0912 . "\x18000e")
	(?\x0913 . "\x18000f")
	(?\x0914 . "\x180010")
	(?\x0915 . "\x180012")
	(?\x0916 . "\x180013")
	(?\x0917 . "\x180014")
	(?\x0918 . "\x180015")
	(?\x0919 . "\x180016")
	(?\x091a . "\x180017")
	(?\x091b . "\x180018")
	(?\x091c . "\x180019")
	(?\x091d . "\x18001a")
	(?\x091e . "\x18001b")
	(?\x091f . "\x18001c")
	(?\x0920 . "\x18001d")
	(?\x0921 . "\x18001e")
	(?\x0922 . "\x18001f")
	(?\x0923 . "\x180020")
	(?\x0924 . "\x180021")
	(?\x0925 . "\x180022")
	(?\x0926 . "\x180023")
	(?\x0927 . "\x180024")
	(?\x0928 . "\x180025")
	(?\x0929 . "\x180026")
	(?\x092a . "\x180027")
	(?\x092b . "\x180028")
	(?\x092c . "\x180029")
	(?\x092d . "\x18002a")
	(?\x092e . "\x18002b")
	(?\x092f . "\x18002c")
	(?\x0930 . "\x18002e")
	(?\x0931 . "\x18002f")
	(?\x0932 . "\x180030")
	(?\x0933 . "\x180031")
	(?\x0934 . "\x180032")
	(?\x0935 . "\x180033")
	(?\x0936 . "\x180034")
	(?\x0937 . "\x180035")
	(?\x0938 . "\x180036")
	(?\x0939 . "\x180037")
	(?\x093a . "[U+093a]")
	(?\x093b . "[U+093b]")
	(?\x093c . "\x180048")
	(?\x093d . "\x180049\x180048")
	(?\x093e . "\x180039")
	(?\x093f . "\x18003a")
	(?\x0940 . "\x18003b")
	(?\x0941 . "\x18003c")
	(?\x0942 . "\x18003d")
	(?\x0943 . "\x18003e")
	(?\x0944 . "\x18003e\x180048")
	(?\x0945 . "\x180042")
	(?\x0946 . "\x18003f")
	(?\x0947 . "\x180040")
	(?\x0948 . "\x180041")
	(?\x0949 . "\x180046")
	(?\x094a . "\x180043")
	(?\x094b . "\x180044")
	(?\x094c . "\x180045")
	(?\x094d . "\x180047")
	(?\x094e . "[U+094e]")
	(?\x094f . "[U+094f]")
	(?\x0950 . "\x180000\x180048")
	(?\x0951 . "\x18004f\x180014")
	(?\x0952 . "\x18004f\x180017")
	(?\x0953 . "[DEVANAGARI GRAVE ACCENT]")
	(?\x0954 . "[DEVANAGARI ACUTE ACCENT]")
	(?\x0955 . "[U+0955]")
	(?\x0956 . "[U+0956]")
	(?\x0957 . "[U+0957]")
	(?\x0958 . "\x180012\x180048")
	(?\x0959 . "\x180013\x180048")
	(?\x095a . "\x180014\x180048")
	(?\x095b . "\x180019\x180048")
	(?\x095c . "\x18001e\x180048")
	(?\x095d . "\x18001f\x180048")
	(?\x095e . "\x180028\x180048")
	(?\x095f . "\x18002d")
	(?\x0960 . "\x180009\x180048")
	(?\x0961 . "\x180006\x180048")
	(?\x0962 . "\x18003a\x180048")
	(?\x0963 . "\x180044\x180048")
	(?\x0964 . "\x180049")
	(?\x0965 . "\x180049\x180049")
	(?\x0966 . "\x180050")
	(?\x0967 . "\x180051")
	(?\x0968 . "\x180052")
	(?\x0969 . "\x180053")
	(?\x096a . "\x180054")
	(?\x096b . "\x180055")
	(?\x096c . "\x180056")
	(?\x096d . "\x180057")
	(?\x096e . "\x180058")
	(?\x096f . "\x180059")
	(?\x0970 . "[U+0970]")
	(?\x0971 . "[U+0971]")
	(?\x0972 . "[U+0972]")
	(?\x0973 . "[U+0973]")
	(?\x0974 . "[U+0974]")
	(?\x0975 . "[U+0975]")
	(?\x0976 . "[U+0976]")
	(?\x0977 . "[U+0977]")
	(?\x0978 . "[U+0978]")
	(?\x0979 . "[U+0979]")
	(?\x097a . "[U+097a]")
	(?\x097b . "[U+097b]")
	(?\x097c . "[U+097c]")
	(?\x097d . "[U+097d]")
	(?\x097e . "[U+097e]")
	(?\x097f . "[U+097f]")))
     (ucs-bengali-to-is13194-alist nil)
     (ucs-assamese-to-is13194-alist nil)
     (ucs-gurmukhi-to-is13194-alist nil)
     (ucs-gujarati-to-is13194-alist nil)
     (ucs-oriya-to-is13194-alist nil)
     (ucs-tamil-to-is13194-alist nil)
     (ucs-telugu-to-is13194-alist nil)
     (ucs-malayalam-to-is13194-alist nil)
     (ucs-kannada-to-is13194-alist nil))
  (dolist (script '(devanagari bengali assamese gurmukhi gujarati
		    oriya tamil telugu malayalam kannada))
   (let ((hashtable (intern (concat "is13194-to-ucs-"
				    (symbol-name script) "-hashtbl" )))
	 (regexp    (intern (concat "is13194-to-ucs-"
				    (symbol-name script) "-regexp"))))
     (set hashtable (make-hash-table :test 'equal :size 128))
     (dolist (x (eval (intern (concat "ucs-" (symbol-name script)
				      "-to-is13194-alist"))))
       (put-char-code-property (car x) 'script script)
       (put-char-code-property (car x) 'iscii (cdr x))
       (puthash (cdr x) (char-to-string (car x)) (eval hashtable)))
      (set regexp (indian-regexp-of-hashtbl-keys (eval hashtable))))))

(defvar is13194-default-repertory 'devanagari)

(defvar is13194-repertory-to-ucs-script
  `((DEF ?\x40 ,is13194-default-repertory)
    (RMN ?\x41 ,is13194-default-repertory)
    (DEV ?\x42 devanagari)
    (BNG ?\x43 bengali)
    (TML ?\x44 tamil)
    (TLG ?\x45 telugu)
    (ASM ?\x46 bengali)
    (ORI ?\x47 oriya)
    (KND ?\x48 kannada)
    (MLM ?\x49 malayalam)
    (GJR ?\x4a gujarati)
    (PNJ ?\x4b gurmukhi)))

;; for guiding find-variable function.
(defvar is13194-to-ucs-devanagari-hashtbl nil)
(defvar is13194-to-ucs-devanagari-regexp nil)
(defvar is13194-to-ucs-bengali-hashtbl nil)
(defvar is13194-to-ucs-bengali-regexp nil)
(defvar is13194-to-ucs-assamese-hashtbl nil)
(defvar is13194-to-ucs-assamese-regexp nil)
(defvar is13194-to-ucs-gurmukhi-hashtbl nil)
(defvar is13194-to-ucs-gurmukhi-regexp nil)
(defvar is13194-to-ucs-gujarati-hashtbl nil)
(defvar is13194-to-ucs-gujarati-regexp nil)
(defvar is13194-to-ucs-oriya-hashtbl nil)
(defvar is13194-to-ucs-oriya-regexp nil)
(defvar is13194-to-ucs-tamil-hashtbl nil)
(defvar is13194-to-ucs-tamil-regexp nil)
(defvar is13194-to-ucs-telugu-hashtbl nil)
(defvar is13194-to-ucs-telugu-regexp nil)
(defvar is13194-to-ucs-malayalam-hashtbl nil)
(defvar is13194-to-ucs-malayalam-regexp nil)
(defvar is13194-to-ucs-kannada-hashtbl nil)
(defvar is13194-to-ucs-kannada-regexp nil)

(defvar indian-ucs-to-is13194-regexp
  ;; only Devanagari is supported now.
  (concat "[" (char-to-string #x0900)
          "-" (char-to-string #x097f) "]")
  "Regexp that matches to conversion.")

(defun indian-ucs-to-iscii-region (from to)
  "Convert the indian UCS characters in the region to ISCII.
Return new end position."
  (interactive "r")
  ;; only Devanagari is supported now.
  (save-excursion
    (save-restriction
      (narrow-to-region from to)
      (goto-char (point-min))
      ;; (let* ((current-repertory is13194-default-repertory))
	(while (re-search-forward indian-ucs-to-is13194-regexp nil t)
	  (replace-match
	   (get-char-code-property (string-to-char (match-string 0))
				   'iscii)));; )
      (point-max))))

(defun indian-iscii-to-ucs-region (from to)
  "Convert the ISCII characters in the region to UCS.
Return new end position."
  (interactive "r")
  ;; only Devanagari is supported now.
  (save-excursion
    (save-restriction
      (narrow-to-region from to)
      (goto-char (point-min))
      (let* ((current-repertory is13194-default-repertory)
	     (current-hashtable
	      (intern (concat "is13194-to-ucs-"
			      (symbol-name current-repertory) "-hashtbl")))
	     (current-regexp
	      (intern (concat "is13194-to-ucs-"
			      (symbol-name current-repertory) "-regexp")))
	     (re (eval current-regexp))
	     (hash (eval current-hashtable)))
	(while (re-search-forward re nil t)
	  (replace-match (gethash (match-string 0) hash ""))))
      (point-max))))

;;;###autoload
(defun indian-compose-region (from to)
  "Compose the region according to `composition-function-table'."
  (interactive "r")
  (save-excursion
    (save-restriction
      (let ((pos from) newpos func (max to))
	(narrow-to-region from to)
	(while (< pos max)
          ;; FIXME: The below seems to assume
          ;; composition-function-table holds functions?  That is no
          ;; longer true, since long ago.
	  (setq func (aref composition-function-table (char-after pos)))
	  (if (fboundp func)
	      (setq newpos (funcall func pos nil)
		    pos (if (and (integerp newpos) (> newpos pos))
			    newpos (1+ pos)))
	    (setq pos (1+ pos))))))))

;;;###autoload
(defun indian-compose-string (string)
  (with-temp-buffer
    (insert string)
    (indian-compose-region (point-min) (point-max))
    (buffer-string)))

;;;###autoload
(defun in-is13194-post-read-conversion (len)
  (let ((pos (point)) endpos)
    (setq endpos (indian-iscii-to-ucs-region pos (+ pos len)))
    (- endpos pos)))

;;;###autoload
(defun in-is13194-pre-write-conversion (from to)
  (let ((buf (current-buffer)))
    (set-buffer (generate-new-buffer " *temp*"))
    (if (stringp from)
	(insert from)
      (insert-buffer-substring buf from to))
    (indian-ucs-to-iscii-region (point-min) (point-max))
    nil))




;;; Backward Compatibility support programs

;; The following provides the conversion from old-implementation of
;; Emacs Devanagari script to UCS.

(defconst indian-2-colum-to-ucs
  '(
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2120   \x184000\x184001\x184002\x184003\x184004\x184005\x184006\x184007\x184008\x184009\x18400a\x18400b\x18400c\x18400d\x18400e
  ("\x184000" . "ँ")
  ("\x184001" . "ं")
  ("\x184002" . "ः")
  ("\x184003" . "अ")
  ("\x184004" . "आ")
  ("\x184005" . "इ")
  ("\x184006" . "ई")
  ("\x184007" . "उ")
  ("\x184008" . "ऊ")
  ("\x184009" . "ऋ")
  ("\x184009\x1840ad" . "रृ")
  ("\x18400a" . "ऎ")
  ("\x18400b" . "ए")
  ("\x18400c" . "ऐ")
  ("\x18400d" . "ऍ")
  ("\x18400e" . "ऒ")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2130 \x18400f\x184010\x184011\x184012\x184013\x184014\x184015\x184016\x184017\x184018\x184019\x18401a\x18401b\x18401c\x18401d\x18401e
  ("\x18400f" . "ओ")
  ("\x184010" . "औ")
  ("\x184011" . "ऑ")
  ("\x184012" . "क")
  ("\x184013" . "ख")
  ("\x184014" . "ग")
  ("\x184015" . "घ")
  ("\x184016" . "ङ")
  ("\x184017" . "च")
  ("\x184018" . "छ")
  ("\x184019" . "ज")
  ("\x18401a" . "झ")
  ("\x18401b" . "ञ")
  ("\x18401c" . "ट")
  ("\x18401d" . "ठ")
  ("\x18401e" . "ड")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2140 \x18401f\x184020\x184021\x184022\x184023\x184024\x184025\x184026\x184027\x184028\x184029\x18402a\x18402b\x18402c\x18402d\x18402e
  ("\x18401f" . "ढ")
  ("\x184020" . "ण")
  ("\x184021" . "त")
  ("\x184022" . "थ")
  ("\x184023" . "द")
  ("\x184024" . "ध")
  ("\x184025" . "न")
  ("\x184026" . "ऩ")
  ("\x184027" . "प")
  ("\x184028" . "फ")
  ("\x184029" . "ब")
  ("\x18402a" . "भ")
  ("\x18402b" . "म")
  ("\x18402c" . "य")
  ("\x18402d" . "य़")
  ("\x18402e" . "र")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2150 \x18402f\x184030\x184031\x184032\x184033\x184034\x184035\x184036\x184037\x184038\x184039\x18403a\x18403b\x18403c\x18403d\x18403e
  ("\x18402f" . "ऱ")
  ("\x184030" . "ल")
  ("\x184031" . "ळ")
  ("\x184032" . "ऴ")
  ("\x184033" . "व")
  ("\x184034" . "श")
  ("\x184035" . "ष")
  ("\x184036" . "स")
  ("\x184037" . "ह")
  ("\x184039" . "ा")
  ("\x18403a" . "ि")
  ("\x18403b" . "ी")
  ("\x18403c" . "ु")
  ("\x18403d" . "ू")
  ("\x18403e" . "ृ")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2160 \x18403f\x184040\x184041\x184042\x184043\x184044\x184045\x184046\x184047\x184048\x184049\x18404a\x18404b\x18404c\x18404d\x18404e
  ("\x18403f" . "ॆ")
  ("\x184040" . "े")
  ("\x184041" . "ै")
  ("\x184042" . "ॅ")
  ("\x184043" . "ॊ")
  ("\x184044" . "ो")
  ("\x184045" . "ौ")
  ("\x184046" . "ॉ")
  ("\x184047" . "्")
  ("\x184048" . "़")
  ("\x184049" . "।")
  ("\x184049\x184049" . "॥")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2170 \x18404f\x184050\x184051\x184052\x184053\x184054\x184055\x184056\x184057\x184058\x184059\x18405a\x18405b\x18405c\x18405d
  ("\x184050" . "०")
  ("\x184051" . "१")
  ("\x184052" . "२")
  ("\x184053" . "३")
  ("\x184054" . "४")
  ("\x184055" . "५")
  ("\x184056" . "६")
  ("\x184057" . "७")
  ("\x184058" . "८")
  ("\x184059" . "९")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2220   \x18405e\x18405f\x184060\x184061\x184062\x184063\x184064\x184065\x184066\x184067\x184068\x184069\x18406a\x18406b\x18406c
  ("\x18405e" . "ज़्र")
  ("\x18405f" . "फ़्र")
  ("\x184060" . "क्र")
  ("\x184061" . "ग्र")
  ("\x184062" . "त्र")
  ("\x184063" . "प्र")
  ("\x184064" . "फ्र")
  ("\x184066" . "श्र")
  ("\x184069" . "रु")
  ("\x18406a" . "रू")
  ("\x18406b" . "ऱु")
  ("\x18406c" . "ऱू")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2230 \x18406d\x18406e\x18406f\x184070\x184071\x184072\x184073\x184074\x184075\x184076\x184077\x184078\x184079\x18407a\x18407b\x18407c
  ("\x184070" . "क्")
  ("\x184071" . "ख्")
  ("\x184072" . "ग्")
  ("\x184073" . "घ्")
  ("\x184075" . "च्")
  ("\x184075\x1840ae" . "च्र्")
  ("\x184077" . "ज्")
  ("\x184078" . "झ्")
  ("\x184079" . "ञ्")
  ("\x184079" . "ञ्")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2240 \x18407d\x18407e\x18407f\x184080\x184081\x184082\x184083\x184084\x184085\x184086\x184087\x184088\x184089\x18408a\x18408b\x18408c
  ("\x18407e" . "ण्")
  ("\x18407f" . "त्")
  ("\x184080" . "थ्")
  ("\x184082" . "ध्")
  ("\x184083" . "न्")
  ("\x184084" . "ऩ्")
  ("\x184085" . "प्")
  ("\x184086" . "फ्")
  ("\x184087" . "ब्")
  ("\x184087" . "ब्")
  ("\x184088" . "भ्")
  ("\x184089" . "म्")
  ("\x18408a" . "य्")
  ("\x18408b" . "य़्")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2250 \x18408d\x18408e\x18408f\x184090\x184091\x184092\x184093\x184094\x184095\x184096\x184097\x184098\x184099\x18409a\x18409b\x18409c
  ("\x18408e" . "ल्")
  ("\x18408f" . "ळ्")
  ("\x184090" . "ऴ्")
  ("\x184091" . "व्")
  ("\x184092" . "श्")
  ("\x184093" . "ष्")
  ("\x184094" . "स्")
  ("\x18409a" . "्य")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2260 \x18409d\x18409e\x18409f\x1840a0\x1840a1\x1840a2\x1840a3\x1840a4\x1840a5\x1840a6\x1840a7\x1840a8\x1840a9\x1840aa\x1840ab\x1840ac
  ("\x18409d" . "ग्र्")
  ("\x18409e" . "घ्न्")
  ("\x1840a0" . "त्त्")
  ("\x1840a1" . "त्र्")
  ("\x1840a2" . "ध्न्")
  ("\x1840a3" . "ध्र्")
  ("\x1840a4" . "प्त्")
  ("\x1840a5" . "श्च्")
  ("\x1840a6" . "श्र्")
  ("\x1840a7" . "श्व्")
  ("\x1840a8" . "न्न्")
  ("\x1840a9" . "क्ष्")
  ("\x1840aa" . "ज्ञ्")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2270 \x1840ad\x1840ae\x1840af\x1840b0\x1840b1\x1840b2\x1840b3\x1840b4\x1840b5\x1840b6\x1840b7\x1840b8\x1840b9\x1840ba\x1840bb
  ("\x1840ad" . "र्")
  ("\x1840ae" . "्र")
  ("\x1840af" . "्र")
  ("\x1840b0" . "क़्")
  ("\x1840b1" . "ख़्")
  ("\x1840b2" . "ग़्")
  ("\x1840b6" . "फ़्")
  ("\x1840b7" . "ज़्")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2320   \x1840bc\x1840bd\x1840be\x1840bf\x1840c0\x1840c1\x1840c2\x1840c3\x1840c4\x1840c5\x1840c6\x1840c7\x1840c8\x1840c9\x1840ca
  ("\x1840bc" . "ॐ")
  ("\x1840c1" . "ऌ")
  ("\x1840c1\x1840ad" . "रॄ")
  ("\x1840c2" . "ॡ")
  ("\x1840c2\x1840ad" . "रॣ")
  ("\x1840c5" . "ॠ")
  ("\x1840c5\x1840ad" . "रॢ")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2330 \x1840cb\x1840cc\x1840cd\x1840ce\x1840cf\x1840d0\x1840d1\x1840d2\x1840d3\x1840d4\x1840d5\x1840d6\x1840d7\x1840d8\x1840d9\x1840da
  ("\x1840ce" . "क़")
  ("\x1840cf" . "ख़")
  ("\x1840d0" . "ग़")
  ("\x1840d5" . "ज़")
  ("\x1840da" . "ड़")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2340 \x1840db\x1840dc\x1840dd\x1840de\x1840df\x1840e0\x1840e1\x1840e2\x1840e3\x1840e4\x1840e5\x1840e6\x1840e7\x1840e8\x1840e9\x1840ea
  ("\x1840db" . "ढ़")
  ("\x1840e4" . "फ़")
  ("\x1840e5" . "ऽ")
  ("\x1840e6" . "ॄ")
  ("\x1840e7" . "ॢ")
  ("\x1840e8" . "ॣ")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2350 \x1840eb\x1840ec\x1840ed\x1840ee\x1840ef\x1840f0\x1840f1\x1840f2\x1840f3\x1840f4\x1840f5\x1840f6\x1840f7\x1840f8\x1840f9\x1840fa
  ("\x1840eb" . "म्न")
  ("\x1840ec" . "म्ल")
  ("\x1840ed" . "हृ")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2360 \x1840fb\x1840fc\x1840fd\x1840fe\x1840ff\x184100\x184101\x184102\x184103\x184104\x184105\x184106\x184107\x184108\x184109\x18410a
  ("\x1840fb" . "ल्ल")
  ("\x1840fc" . "व्न")
  ("\x1840fd" . "व्व")
  ("\x1840fe" . "श्च")
  ("\x1840ff" . "श्न")
  ("\x184100" . "श्ब")
  ("\x184101" . "श्ल")
  ("\x184102" . "श्व")
  ("\x184103" . "ष्ट्र्य")
  ("\x184104" . "ष्ट्य")
  ("\x184105" . "ष्ट्व")
  ("\x184106" . "ष्ट")
  ("\x184107" . "ष्ठ")
  ("\x184108" . "स्न")
  ("\x184109" . "स्र")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2370 \x18410b\x18410c\x18410d\x18410e\x18410f\x184110\x184111\x184112\x184113\x184114\x184115\x184116\x184117\x184118\x184119
  ("\x18410b" . "ह्ण")
  ("\x18410c" . "ह्न")
  ("\x18410d" . "ह्म")
  ("\x18410e" . "ह्य")
  ("\x18410f" . "ह्र")
  ("\x184110" . "ह्ल")
  ("\x184111" . "ह्व")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2420   \x18411a\x18411b\x18411c\x18411d\x18411e\x18411f\x184120\x184121\x184122\x184123\x184124\x184125\x184126\x184127\x184128
  ("\x18411a" . "क्त्र्य")
  ("\x18411b" . "क्त्व")
  ("\x18411c" . "क्त्य")
  ("\x18411d" . "क्न्य")
  ("\x18411e" . "क्र्य")
  ("\x18411f" . "क्व्य")
  ("\x184120" . "क्क")
  ("\x184121" . "क्त")
  ("\x184122" . "क्न")
  ("\x184123" . "क्म")
  ("\x184124" . "क्य")
  ("\x184125" . "क्ल")
  ("\x184126" . "क्व")
  ("\x184127" . "क्ष")
  ("\x184128" . "घ्न")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2430 \x184129\x18412a\x18412b\x18412c\x18412d\x18412e\x18412f\x184130\x184131\x184132\x184133\x184134\x184135\x184136\x184137\x184138
  ("\x184129" . "ङ्क्त्य")
  ("\x18412a" . "ङ्क्ष्व")
  ("\x18412b" . "ङ्क्त")
  ("\x18412c" . "ङ्क्ष")
  ("\x18412d" . "ङ्घ्र")
  ("\x18412e" . "ङ्क्य")
  ("\x18412f" . "ङ्ख्य")
  ("\x184130" . "ङ्ग्य")
  ("\x184131" . "ङ्घ्य")
  ("\x184132" . "ङ्क")
  ("\x184133" . "ङ्ख")
  ("\x184134" . "ङ्ग")
  ("\x184135" . "ङ्घ")
  ("\x184136" . "ङ्ङ")
  ("\x184137" . "ङ्न")
  ("\x184138" . "ङ्म")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2440 \x184139\x18413a\x18413b\x18413c\x18413d\x18413e\x18413f\x184140\x184141\x184142\x184143\x184144\x184145\x184146\x184147\x184148
  ("\x184139" . "ङ्य")
  ("\x18413a" . "च्च")
  ("\x18413b" . "च्ञ")
  ("\x18413c" . "छ्य")
  ("\x18413d" . "ज्र")
  ("\x18413e" . "ज्ञ")
  ("\x18413f" . "ञ्च")
  ("\x184140" . "ञ्ज")
  ("\x184141" . "ट्क")
  ("\x184142" . "ट्ट")
  ("\x184143" . "ट्ठ")
  ("\x184144" . "ट्य")
  ("\x184145" . "ठ्य")
  ("\x184146" . "ड्ग्य")
  ("\x184147" . "ड्घ्र")
  ("\x184148" . "ड्र्य")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2450 \x184149\x18414a\x18414b\x18414c\x18414d\x18414e\x18414f\x184150\x184151\x184152\x184153\x184154\x184155\x184156\x184157\x184158
  ("\x184149" . "ड्ग")
  ("\x18414a" . "ड्घ")
  ("\x18414b" . "ड्ड")
  ("\x18414c" . "ड्म")
  ("\x18414d" . "ड्य")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2460 \x184159\x18415a\x18415b\x18415c\x18415d\x18415e\x18415f\x184160\x184161\x184162\x184163\x184164\x184165\x184166\x184167\x184168
  ("\x184159" . "ढ्य")
  ("\x18415a" . "त्त")
  ("\x18415b" . "त्न")
  ("\x18415c" . "द्द्य")
  ("\x18415d" . "द्ध्य")
  ("\x18415e" . "द्भ्य")
  ("\x18415f" . "द्र्य")
  ("\x184160" . "द्व्य")
  ("\x184161" . "द्ग्र")
  ("\x184162" . "द्घ्र")
  ("\x184163" . "द्द्व")
  ("\x184164" . "द्ध्व")
  ("\x184165" . "द्ग")
  ("\x184166" . "द्घ")
  ("\x184167" . "द्द")
  ("\x184168" . "द्ध")
  ;;      0 1 2 3 4 5 6 7 8 9 a b c d e f
  ;;2470 \x184169\x18416a\x18416b\x18416c\x18416d\x18416e\x18416f\x184170\x184171\x184172\x184173\x184174\x184175\x184176\x184177
  ("\x184169" . "द्न")
  ("\x18416a" . "द्ब")
  ("\x18416b" . "द्भ")
  ("\x18416c" . "द्म")
  ("\x18416d" . "द्य")
  ("\x18416e" . "द्व")
  ("\x18416f" . "ध्न")
  ("\x184170" . "न्न")
  ("\x184171" . "प्त")
  ("\x184172" . "प्न")
  ("\x184173" . "प्ल")
  ("\x184174" . "ब्न")
  ("\x184175" . "ब्ब")
  ("\x184176" . "ब्व")
  ("\x184177" . "भ्न")))

(defconst indian-2-column-to-ucs-regexp
  "\x184049\x184049\\|\x184075\x1840ae\\|[\x1840c1\x1840c2\x184009\x1840c5]\x1840ad\\|[\x184000-\x184177]")

(put 'indian-2-column-to-ucs-chartable 'char-table-extra-slots 1)
(defconst indian-2-column-to-ucs-chartable
  (let ((table (make-char-table 'indian-2-column-to-ucs-chartable))
	(alist nil))
    (dolist (elt indian-2-colum-to-ucs)
      (if (= (length (car elt)) 1)
	  (aset table (aref (car elt) 0) (cdr elt))
	(setq alist (cons elt alist))))
    (set-char-table-extra-slot table 0 alist)
    table))

;;;###autoload
(defun indian-2-column-to-ucs-region (from to)
  "Convert old Emacs Devanagari characters to UCS."
  (interactive "r")
  (save-excursion
    (save-restriction
      (let (;; (pos from)
	    (alist (char-table-extra-slot indian-2-column-to-ucs-chartable 0)))
	(narrow-to-region from to)
	(decompose-region from to)
	(goto-char (point-min))
	(while (re-search-forward indian-2-column-to-ucs-regexp nil t)
	  (let ((len (- (match-end 0) (match-beginning 0)))
		subst)
	    (if (= len 1)
		(setq subst (aref indian-2-column-to-ucs-chartable
				  (char-after (match-beginning 0))))
	      (setq subst (cdr (assoc (match-string 0) alist))))
	    (replace-match (if subst subst "?"))))
	(indian-compose-region (point-min) (point-max))))))

(provide 'ind-util)

;;; ind-util.el ends here
