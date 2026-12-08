# remacs

GNU Emacs 31.1 互換のエディタを Rust で実装したものです。Lisp
ランタイム（reader・評価器・バイトコード VM・printer）、
バッファ/エディタコア、フロントエンドはすべてネイティブ Rust で、
実際の GNU Emacs Lisp ライブラリ（`lisp/` 以下 1,600+ ファイル、
GNU Emacs 31.1 から移植）を実行します。

> **補足:** 名前は同じですが、元の remacs プロジェクト（Emacs の C
> コアを Rust に移植したもの）ではありません。本プロジェクトでは
> ランタイム全体が Rust で、GNU Emacs と共有するのは Lisp
> ライブラリと外部挙動です。

## 構成と単独実行

Cargo workspace で処理系・CLI・GUI・同梱 Lisp ライブラリを分離しています。

| クレート | 責務 |
| --- | --- |
| `remacs-runtime` | Lisp 評価器、Emacs のバッファ・フレーム状態、共通描画・コマンドループ |
| `remacs-libraries` | `lisp/` と `lisp-elc/` の同梱データ。処理系への依存なし |
| `remacs-cli` | 引数解析、起動処理、端末 UI |
| `remacs-gui` | GPUI 表示、OS 入力、評価スレッドとの通信 |
| `remacs` | 既存 API と統合実行ファイルの互換ファサード |

```sh
cargo run -p remacs-runtime --bin remacs-lisp -- --eval '(+ 1 2)'
cargo run -p remacs-cli -- --batch --eval '(princ (+ 1 2))'
cargo run -p remacs-cli -- -nw
cargo run -p remacs-gui -- README.ja.md
cargo build --no-default-features # GPUI なしの統合 CLI
python3 tools/check_architecture.py
```

処理系単独では GUI・端末ライブラリをビルドしません。`remacs-lisp` は
`--eval`、`--load`、`--script` と、引数なしでの標準入力を扱います。
GNU CLI 互換のオプション処理には `remacs-cli` を使います。
詳細は [構成と依存境界](docs/architecture.md) を参照してください。

## 機能

- **Emacs Lisp ランタイム** — 完全な評価器：スペシャルフォーム、
  マクロ、レキシカル＋ダイナミック binding、クロージャ、
  `catch`/`throw`、`unwind-protect`、GNU と同じ透過性セマンティクスを
  持つ `symbols-with-pos`（位置付きシンボル）、`defvar`/`defcustom`、
  advice、`cl-generic`、ダンプ済みライブラリの feature モデル。
- **バイトコード実行** — 本物の GNU `#[...]` 実行器
  （`crates/runtime/src/lisp/bytecode.rs`）：`.elc` のロードと実行に対応し、
  `byte-switch` のジャンプテーブル、ハンドラフレーム、
  インタプリタの `catch_tags` 契約も実装。`byte-compile-file` が
  実際のバイトコードを生成します。
- **ネイティブコンパイル** — libgccjit ではなく生成 C パイプライン：
  `.el` → C → システム `cc` → `.eln` 共有オブジェクト → `dlopen`。
  `cc` が使える環境では `(native-comp-available-p)` が `t`。
  `-f` 経由で `batch-native-compile` も利用可能。ファイルのコンパイルで
  `native-comp-speed` を `-1` にすると、`.eln` にバイトコードを格納します。
  `native-compile-async` は別のバッチプロセスでコンパイルします。
  対話中に読み込んだ対象のバイトコードはバックグラウンドで自動コンパイルします。
- **C 動的モジュール** — GNU Emacs 31 のモジュール ABI を使い、
  macOS の `.so`・`.dylib` を `module-load`、`load`、`require`、
  オートロードから読み込めます。開発用の `include/emacs-module.h` は
  `Remacs.app/Contents/Resources/include/` にも同梱されます。
  モジュールの開発時には `--module-assertions` を指定すると、API を呼ぶ
  スレッドや、環境ポインターと Lisp オブジェクトへの参照の有効期間を検査できます。
- **デーモンセッション** — macOS で `--fg-daemon[=名前]` または
  `--daemon[=名前]` を指定すると、同梱の Emacs サーバーが起動します。
  GNU `emacsclient --eval` から実行中のセッションで Lisp を評価できます。
  `emacsclient --create-frame` でネイティブウィンドウを開き、
  `emacsclient --tty` でクライアントの端末から編集できます。
  クライアントのフレームをすべて閉じた後も、サーバーは接続を受け付けます。
- **macOS の WebKit xwidget** — `xwidget-webkit-browse-url` でエディタ内に
  ネイティブの WebKit ビューを開きます。ページ内のインクリメンタル検索、
  Lisp からのキー転送、同じビューでのポップアップ遷移、Lisp 経由の
  ダウンロード、アップロード時のファイル選択、JavaScript の非同期
  コールバックに対応しています。
- **フロントエンド**
  - crossterm による端末 UI（`-nw` / TTY がデフォルト）。
  - [gpui](https://gpui.rs) による GPU 描画 GUI — 評価器は専用の
    ロジックスレッドに置き、ウィンドウは `render_grid` のスナップショットを
    latest-wins チャネルで描画するため、Lisp 実行中も UI が
    ブロックしません。
  - macOS NeXTstep レイヤ（`crates/runtime/src/lisp/builtins/nsgui.rs`）：dlopen した
    `libobjc.A.dylib` + `objc_msgSend` 経由で本物の AppKit /
    Foundation を呼び出します — `ns-list-colors`、`x-create-frame`、
    `x-file-dialog`、`ns-badge`、`ns-begin-drag`、サービス等。
- **ライブラリカバレッジ** — GNU Emacs 31.1 の Lisp ツリー全体が
  `lisp/` 以下にフラットに置かれ、`EMBEDDED_LISP`
  （`crates/libraries/src/lib.rs`）で埋め込まれています。`require`/`load` は
  これに対して解決します。起動は `crates/runtime/src/lisp/prelude.el` が駆動します。
- **データ型とプリミティブ** — バッファ（gap buffer）、マーカー、
  window/frame、ハッシュテーブル、char-table、bool-vector、
  record、正規表現、CJK テーブル含む charset、プロセス、タイマー、
  sqlite3、JSON、XML/HTML（html5ever）、tree-sitter 文法。
- **外部ライブラリ** — 実行時に dlopen する任意ライブラリ：
  GnuTLS（暗号 + TLS セッション）、Little CMS 2、D-Bus
  （同期/非同期呼出・シグナル・サービス登録）、kqueue
  file-notify。
- **Tree-sitter** — `treesit-*` プリミティブ、parser/node/query
  record、述語、notifier、included range。文法は GNU と同様に
  `~/.emacs.d/tree-sitter/` 等からロードします。

## ビルド

```sh
cargo build            # デバッグ
cargo build --profile debugging # 依存ライブラリも含む完全なデバッグ情報
cargo build --release  # 最適化
```

通常の開発ビルドは行番号のデバッグ情報を残し、外部依存を未最適化で
コンパイルします。変数情報を含む完全なデバッグ情報が必要な場合は
`debugging` profile を指定してください。

Rust 2024 edition。crates 以外のビルド時依存はありません。
任意ライブラリ（`libgnutls`、`liblcms2`、`libdbus-1`）は実行時に
dlopen されるため、なくても remacs は動作します（対応する feature が
提供されないだけです）。ネイティブコンパイルには動作する `cc` が
必要です。

macOS では `makers bundle-macos` で `target/fast-dev/Remacs.app` を作成できます。
アプリには Lisp ライブラリ、テーマ、チュートリアル、Info マニュアルとヘルプ用の
`DOC` が同梱されます。バンドルはローカル実行用にアドホック署名され、
Finder の「このアプリケーションで開く」と macOS のサービスから利用できます。
最適化版は `cargo build --release --bin remacs` の後に
`python3 tools/package_macos_app.py --profile release` を実行すると
`target/release/Remacs.app` に作成されます。
Apple Silicon 上で Universal 版を作る場合は、同じチェックアウトで
`cargo build --release --target x86_64-apple-darwin --bin remacs` も実行し、
パッケージ作成時に `--universal-with target/x86_64-apple-darwin/release/remacs`
を指定します。両アーキテクチャは同じ Lisp ライブラリを使い、
ネイティブコンパイルのキャッシュは個別に保存します。
任意の共有ライブラリは、実行中のアーキテクチャと一致する必要があります。
別の場所にある GnuTLS を使う場合は、`REMACS_GNUTLS_LIBRARY` に
dylib のパスを指定します。

## 実行

```sh
remacs                     # GUI（gpui）/ TUI（プラットフォーム依存）
remacs -nw                 # 端末 UI
remacs FILE...             # ファイルを開く
remacs --batch --eval '(message "hi %s" 42)'
remacs -Q --batch -l myfile.el
remacs --script script.el
remacs --batch -f batch-native-compile lisp/foo.el
remacs --version
remacs --help
```

バッチモードは GNU と同様に `--funcall/-f`、`--load/-l`、
`--eval`/`--execute` を処理し、`command-line-args-left` を消費します。

## 開発

診断用環境変数（すべて env ゲート付き。未設定なら無効）：

| 変数 | 効果 |
| --- | --- |
| `PRELUDE_MAX` | prelude 評価を打ち切る（init の二分探索用） |
| `--ieval` | トップレベルフォームを対話的に二分探索 |
| `WHILE_WATCH` | eval レベルの `while` ループをトレース |
| `REMACS_TRACE_BC` | バイトコードの PC/opcode/スタックをトレース |
| `REMACS_BT_ERR` | `signal` 時に Lisp スタックをダンプ（内容フィルタ指定可） |
| `DBG_FUNCALL` | `funcall`/呼出しディスパッチをトレース |

`lisp/*.el` を追加・削除した後は `EMBEDDED_LISP` エントリを再生成：

```sh
python3 tools/gen_embedded.py
```

### テスト

```sh
cargo test --test lisp_core     # 評価器/reader/print/equality コア
cargo test --test lisp_libs     # Lisp ライブラリプローブ
cargo test --test nativecomp    # .eln パイプライン（cc 必須）
cargo test --test nsgui         # macOS 限定の NS プリミティブ
cargo test --test extlib        # gnutls/lcms2/dbus/filenotify（低速）
cargo test --test compat        # GNU parity のコマンド検証
```

注意：ほとんどの `ev()` 呼出しは prelude 全体を起動するため各 ~30 秒
かかり、スイートは重いです。テスト名を指定して個別実行を推奨します。

移植済みファイルと GNU ソースのバイト比較：

```sh
GNU=/nix/store/...-emacs-unstable-31.1/share/emacs/31.1/lisp
gzip -dc $GNU/emacs-lisp/byte-opt.el.gz | cmp - lisp/byte-opt.el
```

## 既知の制限

- ネイティブコンパイルは独自の C バックエンドを使います。
  `comp-dry-run` は `comp.el` の Lisp コンパイラパスを実行します。
  `comp-libgccjit-version` → nil。
- プラットフォーム限定ファイル（`*-win`、android）は GNU と同様に
  macOS ではロードに失敗します。

詳細な移植ノート（レイアウト、EMBEDDED_LISP の規則、
NS/ネイティブコンパイルのアーキテクチャ、検証手順）は
`AGENTS.md` を参照してください。

## ライセンス

GNU General Public License v3（`LICENSE` 参照）。`lisp/` と `etc/`
以下の Lisp ライブラリファイルは GNU Emacs 31.1 由来で、それぞれの
著作権表示を保持しています。
