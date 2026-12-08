# remacs

A GNU Emacs 31.1-compatible editor implemented in Rust. The Lisp
runtime — reader, evaluator, byte-code VM, printer — the buffer/editor
core, and the front-ends are all native Rust, and it runs the actual
GNU Emacs Lisp libraries (1,600+ files under `lisp/`, ported from
GNU Emacs 31.1).

> **Note:** despite the name, this is not the original remacs project
> (which translated Emacs's C core). Here the whole runtime is Rust;
> what is shared with GNU Emacs is the Lisp library and external
> behavior.

## Workspace and standalone execution

The workspace separates `remacs-runtime` (evaluator and Emacs editor state),
`remacs-libraries` (bundled Lisp data), `remacs-cli` (startup and terminal),
and `remacs-gui` (GPUI and OS input). The root package preserves the existing
`remacs` API and integrated executable.

```sh
python3 tools/guarded_exec.py --preset focused-test --timeout 300 -- \
  cargo run -p remacs-runtime --bin remacs-lisp -- --eval '(+ 1 2)'
python3 tools/guarded_exec.py --preset focused-test --timeout 300 -- \
  cargo run -p remacs-cli -- --batch --eval '(princ (+ 1 2))'
makers run-nw
makers run README.md
python3 tools/guarded_exec.py --preset build -- \
  cargo build --no-default-features # Integrated CLI without GPUI
python3 tools/check_architecture.py
```

The standalone runtime has no GUI or terminal dependencies. `remacs-lisp`
supports ordered `--eval`, `--load`, `--script` actions, or standard input
with no arguments. Use `remacs-cli` for GNU-compatible startup options.
See [architecture and dependency boundaries](docs/architecture.md).

## Features

- **Emacs Lisp runtime** — full evaluator: special forms, macros,
  lexical + dynamic binding, closures, `catch`/`throw`, `unwind-protect`,
  `symbols-with-pos` (positioned symbols) with GNU's transparency
  semantics, `defvar`/`defcustom`, advice, `cl-generic`, and the
  dumped-library feature model.
- **Byte-code execution** — a real GNU `#[...]` executor
  (`crates/runtime/src/lisp/bytecode.rs`): loads and runs `.elc` files, including
  `byte-switch` jump tables, handler frames, and the interpreter
  `catch_tags` contract. `byte-compile-file` produces real bytecode.
- **Native compilation** — a generated-C pipeline instead of
  libgccjit: `.el` → C → system `cc` → `.eln` shared object →
  `dlopen`. `(native-comp-available-p)` is `t` when `cc` works;
  `batch-native-compile` is supported via `-f`. File compilation with
  `native-comp-speed` set to `-1` stores bytecode in the `.eln`.
  `native-compile-async` uses separate batch compiler processes.
  Eligible bytecode loaded interactively is compiled in the background.
- **C dynamic modules** — `module-load`, `load`, `require`, and autoloads
  support the GNU Emacs 31 module ABI. On macOS both `.so` and `.dylib`
  modules can register Lisp functions. The public header is
  `include/emacs-module.h` and ships in `Remacs.app/Contents/Resources/include/`.
  Start with `--module-assertions` to check module calls and the lifetimes of
  environment pointers and Lisp references while debugging an extension.
- **Daemon sessions** — `--fg-daemon[=NAME]` and `--daemon[=NAME]` run the
  bundled Emacs server on macOS. Use GNU `emacsclient --eval` to evaluate
  Lisp in the running session or `emacsclient --create-frame` to open a
  native editor window. Use `emacsclient --tty` to edit in the client's
  terminal. The server stays available after client frames close.
- **WebKit xwidgets on macOS** — `xwidget-webkit-browse-url` opens a native
  WebKit view inside an editor window. It supports incremental search, key
  forwarding from Lisp, same-view popup navigation, Lisp download prompts,
  a native file picker for uploads, and asynchronous JavaScript callbacks.
- **Front-ends**
  - Terminal UI via crossterm (`-nw` / TTY default).
  - GPU-rendered GUI via [gpui](https://gpui.rs) — the evaluator lives
    on its own logic thread; the window paints `render_grid` snapshots
    over a latest-wins channel, so the UI never blocks on Lisp.
  - macOS NeXTstep layer (`crates/runtime/src/lisp/builtins/nsgui.rs`): real AppKit /
    Foundation calls through dlopen'd `libobjc.A.dylib` +
    `objc_msgSend` — `ns-list-colors`, `x-create-frame`,
    `x-file-dialog`, `ns-badge`, `ns-begin-drag`, services, etc.
- **Library coverage** — all of GNU Emacs 31.1's Lisp tree lives flat
  under `lisp/` and is embedded via `EMBEDDED_LISP`
  (`crates/libraries/src/lib.rs`); `require`/`load` resolve against it. Startup
  is driven by `crates/runtime/src/lisp/prelude.el`.
- **Data types & primitives** — buffers (gap buffer), markers,
  windows/frames, hash tables, char-tables, bool-vectors, records,
  regexps, charsets incl. CJK tables, processes, timers, FFI-free
  sqlite3, JSON, XML/HTML (html5ever), tree-sitter grammars.
- **External libraries** — optional dlopen'd libs: GnuTLS (crypto +
  TLS sessions), Little CMS 2, D-Bus (sync/async calls, signals,
  service registration), kqueue file-notify.
- **Tree-sitter** — `treesit-*` primitives, parser/node/query records,
  predicates, notifiers, included ranges; load grammars from
  `~/.emacs.d/tree-sitter/` like GNU.

## Building

```sh
python3 tools/guarded_exec.py --preset build -- cargo build
python3 tools/guarded_exec.py --preset build -- cargo build --profile fast-dev
python3 tools/guarded_exec.py --preset build -- cargo build --profile debugging
python3 tools/guarded_exec.py --preset build -- cargo build --release
```

The default development build keeps line-table debug info and compiles
third-party dependencies without optimization. Use the `debugging` profile
when you need full debug info, including variables in dependencies.
Use `fast-dev` for quicker edit/build cycles when slower runtime performance
and the lack of debug symbols are acceptable. It keeps incremental compilation
enabled; its first build uses a separate profile directory.
For runtime-only changes, use
`python3 tools/guarded_exec.py --preset check -- cargo check -p remacs-runtime`;
it skips code generation and linking for faster feedback.

ビルドとテストは `tools/guarded_exec.py` を通して実行してください。監視役は
プロセスグループ全体の RSS、実行時間、CPU 時間、ログサイズを制限し、上限超過や
監視中断時には子プロセスを終了します。`makers build`、`makers check`、
`makers clippy`、`makers test` もこの監視役を使います。メモリー上限は 200ms 間隔で
RSS を確認して適用します。上限は環境変数 `REMACS_GUARD_TIMEOUT`、
`REMACS_GUARD_RSS_MIB`、`REMACS_GUARD_CPU_SECS`、`REMACS_GUARD_LOG_MIB` で
調整できます。通常の `cargo` を直接実行すると監視されないため、上記の形式か
`makers build` / `makers check` / `makers clippy` / `makers test` を使ってください。

| 実行種別 | 経過時間上限 | グループ RSS 上限 | CPU 上限（各プロセス） | ログ上限 |
| --- | ---: | ---: | ---: | ---: |
| ビルド・型チェック | 30 分 | 8 GiB | 30 分 | 32 MiB |
| 個別テスト | 2 分 | 4 GiB | 2 分 | 20 MiB |
| 全テスト | 60 分 | 8 GiB | 60 分 | 32 MiB |

Rust 2024 edition. No external build-time dependencies beyond crates;
optional libraries (`libgnutls`, `liblcms2`, `libdbus-1`) are dlopen'd
at runtime — remacs works without them and just doesn't provide the
corresponding features. DTD-bearing XML additionally uses the system
`libxml2` runtime (or `REMACS_LIBXML2_LIBRARY`). Without it, ordinary
XML still uses quick-xml, while a document with a DOCTYPE returns nil
rather than ignoring its declarations. External DTDs and entities are
not loaded. Native compilation needs a working `cc`.

## Running

```sh
remacs                     # GUI (gpui) / TUI depending on platform
remacs -nw                 # terminal UI
remacs FILE...             # open files
remacs --batch --eval '(message "hi %s" 42)'
remacs -Q --batch -l myfile.el
remacs --script script.el
remacs --batch -f batch-native-compile lisp/foo.el
remacs --version
remacs --help
```

Batch mode also honors `--funcall/-f`, `--load/-l`, `--eval`/`--execute`,
and consumes `command-line-args-left` like GNU.

On macOS, `makers bundle-macos` creates an ad-hoc signed
`target/fast-dev/Remacs.app` with the Lisp libraries, themes, tutorials,
Info manuals and GNU 31.1 documentation strings. Finder can open documents
in the app. Its Services open selected text or files and compose mail.
For an optimized app, run `cargo build --release --bin remacs` followed by
`python3 tools/package_macos_app.py --profile release`. The result is
`target/release/Remacs.app`.
For a Universal app on Apple Silicon, also build
`cargo build --release --target x86_64-apple-darwin --bin remacs` from the
same checkout. Pass `--universal-with target/x86_64-apple-darwin/release/remacs`
to the packaging command. Both architectures use the same Lisp resources
and keep separate native compilation caches.
Optional shared libraries must match the running architecture. To use a
GnuTLS library at a custom path, set `REMACS_GNUTLS_LIBRARY` to its dylib.

## Development

Diagnostics (all env-gated, inert unless set):

| Variable | Effect |
| --- | --- |
| `PRELUDE_MAX` | truncate prelude evaluation (bisect init) |
| `--ieval` | interactively bisect a top-level form |
| `WHILE_WATCH` | trace eval-level `while` loops |
| `REMACS_TRACE_BC` | trace bytecode PC/opcode/stack |
| `REMACS_BT_ERR` | dump the Lisp stack on `signal` (optional content filter) |
| `DBG_FUNCALL` | trace `funcall`/call dispatch |

Regenerate `EMBEDDED_LISP` entries after adding/removing `lisp/*.el`:

```sh
python3 tools/gen_embedded.py
```

### Tests

```sh
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test lisp_core -- --test-threads=1
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test lisp_libs -- --test-threads=1
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test nativecomp -- --test-threads=1
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test nsgui -- --test-threads=1
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test extlib -- --test-threads=1
python3 tools/guarded_exec.py --preset focused-test -- \
  cargo test --test compat -- --test-threads=1
```

Note: most `ev()` calls boot the full prelude (~30 s each), so the
suites are heavy; prefer running a single test by name.

Byte-compare a ported file against GNU's source:

```sh
GNU=/nix/store/...-emacs-unstable-31.1/share/emacs/31.1/lisp
gzip -dc $GNU/emacs-lisp/byte-opt.el.gz | cmp - lisp/byte-opt.el
```

## Known limitations

- Native compilation uses a C backend. `comp-dry-run` runs the Lisp
  compiler passes from `comp.el`. `comp-libgccjit-version` returns nil.
- Platform-gated files (`*-win`, android) fail to load on macOS, as in
  GNU.

See `AGENTS.md` for detailed port notes (layout, EMBEDDED_LISP rules,
NS/native-comp architecture, verification recipes).

## License

GNU General Public License v3 (see `LICENSE`). The Lisp library files
under `lisp/` and `etc/` are taken from GNU Emacs 31.1 and carry their
own copyright notices.
