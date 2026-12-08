# Runtime services and platform integrations

## Tree-sitter support (`crates/runtime/src/lisp/builtins/treesit.rs`)

Implemented: grammar loading via `libloading` (lookup order:
`treesit-extra-load-path`, `user-emacs-directory/tree-sitter/`, then bare
library names; `~` expanded via `expand-file-name`), all `treesit-*`
primitives (parser/node/query records stored in `Interp::treesit`,
predicates `#eq?`/`#match?`/`#pred?`, searches, sparse trees, notifiers,
included ranges, ABI queries). Grammar .dylib/.so files must be built
separately (e.g. `~/.emacs.d/tree-sitter/libtree-sitter-<lang>.dylib`),
same as GNU.

Design notes:

- Objects are Lisp records `[treesit-parser ID]` / `[treesit-node PID
  NID GENERATION]` / `[treesit-compiled-query ID]`; `print.rs` renders them as
  `#<treesit-...>'.
- **Never derive nodes from `Tree::clone()`** — it's `ts_tree_copy` (a
  *different* `TSTree`; root id even differs). Nodes must come from the
  parser's *stored* tree — see `stored_root()` which detaches via
  `Node::into_raw`/`from_raw`.
- `SharedText` publishes physical insert/delete/character/reset edits to
  weak Rust observers, independently of Lisp modification hooks. Each
  parser owns an edited copy of its last tree plus the visible UTF-8
  input/bounds. Apply every edit in order: combining distant edits into
  one replacement gives correct syntax but incorrect notifier ranges.
  The original tree remains stored for existing Lisp nodes until parsing
  succeeds. Nodes never come from the edited copy. Parser deletion drops
  its subscription; text-storage changes reattach it, and independent
  buffer copies start without observers. Narrowing/context changes sync
  the visible input separately. Regressions: `qa_treesit_edit` and the
  UTF-8 point/edit-observer lifetime unit checks.
- Parsers belong to the requested buffer, including indirect buffers.
  Resolve/reuse/list them by that buffer's identity, not its base buffer.
  Shared text edits reach each parser through the physical edit observers;
  narrowing, parse generations, tags, included ranges and buffer lifetime
  remain independent. Regression: `tests/qa_treesit_indirect.el`.
- Node staleness is GNU-style: `check_node` compares `parse_count`;
  `treesit-node-check 'outdated` is passive (nil until a reparse
  happens elsewhere). Node records and cache keys include that generation:
  native node-id reuse cannot refresh an old Lisp node. Outdated printing
  returns `#<treesit-node-outdated>` before accessing the native node,
  whose original tree may already be freed. Same-generation wrappers
  remain `equal` and `treesit-node-eq` while distinct under `eq`.
  Regression: `tests/qa_treesit_node_generation.el`.
- Query capture uses raw `ts_query_cursor_next_match` FFI; a match may
  carry 0 captures (predicate-only patterns).
  Query `#match?` regexps are always case-sensitive, independent of
  `case-fold-search`; leave that variable's value unchanged. Regression:
  `tests/qa_treesit_query_case.el`.
  Predicate capture-name lookup selects the last same-name capture in
  each match, matching GNU's reversed internal capture list. Public
  capture/group/node-only results retain query order. This applies to
  `#eq?`, `#match?` and `#pred?`; it is not an all-captures test.
  Regression: `tests/qa_treesit_repeat_capture.el`.
- Included-range validation runs in list order with fixnum endpoints.
  Bounds/ordering/overlap errors carry GNU's explanation and the original
  whole range list; improper-list errors also retain that original list.
  Validate each prefix before inspecting its tail and retain cycle
  detection. Regression: `tests/qa_treesit_ranges.el`.
- Notifier add/remove validate the parser before checking `symbolp`;
  symbols need not be bound to functions. Registration is unique by `eq`,
  public lists are fresh copies in registration order, and dispatch runs
  the latest registration first. Regression: `tests/qa_treesit_notifiers.el`.
- `treesit-node-type` and `treesit-node-field-name-for-child` return
  *strings* (not symbols) like GNU.
- `treesit-language-available-p` with DETAIL returns `(t . nil)` /
  `(nil . signal-data)`; `treesit-library-abi-version` returns an int
  (min-compatible when arg non-nil).

Verified: `treesit.el`, `json-ts-mode`, `c-ts-mode`, `rust-ts-mode`
load, parse, and fontify correctly under `--batch`.

## Subprocess pipe and PTY transports (`crates/runtime/src/lisp/process/child.rs`)

`make-process` selects stdin and stdout independently: `pipe`, `pty`, or
the `(INPUT . OUTPUT)` pair; nil on either side inherits the dynamic
`process-connection-type`. Stderr shares stdout unless explicitly separated.
`process-tty-name` accepts `stdin`, `stdout`, or `stderr` to inspect a stream;
its nil default reports a terminal used by either side.

`ProcIo::Child` owns separate stdin/stdout descriptors plus an optional PTY
control descriptor. Every descriptor is close-on-exec. Pipes preserve raw
control bytes; `process-send-eof` drains pending input and closes only the
stdin writer, leaving stdout readable. Later writes to a still-running
pipe child are discarded, matching GNU's `/dev/null` redirection. PTY input
keeps GNU's canonical discipline and VEOF behavior. Normal exit, deletion
and failed spawn release all owned descriptors, including separate stderr.
Observe child exit before draining output so final bytes cannot arrive
between an empty read and a decision to close the channel.
Status queries can observe the child's exit before filter and sentinel
delivery. A later wait drains output before notifying the sentinel. Explicit
deletion discards pending output and retains the observed exit code.

On macOS, `interrupt-process`, `quit-process`, and `stop-process` with a
non-nil foreground-group argument use the PTY's configured interrupt, quit,
or suspend byte. The byte goes through the pending input queue without
character-code conversion. The direct signal path applies when a control
character is unavailable or disabled. `qa_process` covers the configured
bytes on a raw PTY and the fallback for a disabled interrupt character.

Process output and callbacks belong to the creating Lisp thread until
`set-process-thread` changes ownership. An unlocked process can be serviced
by any thread. Explicitly waiting on another thread's process signals an
error, and finishing a thread releases its process locks. After accepted
`kill-emacs` hooks, the runtime kills and reaps owned child groups before
the host exits, including active compiler workers.

Regressions: `qa_process_connection.el` checks GNU's transport matrix and
stream selectors; `tests/process_pipe.rs` verifies kernel FIFOs, raw bytes,
EOF, descriptor closure and failed-spawn cleanup.

`process-send-eof` half-closes TCP and Unix streams with `shutdown(Write)`
while retaining their read descriptor and live status. `Proc.write_eof`
models GNU's subsequent `/dev/null` writes: validate/encode normally, then
discard output, including TLS output, and make repeated EOF harmless.
Pending TCP connections finish through the existing event-loop wait;
listeners signal a not-running error and datagram EOF remains a no-op.
Return the original argument, including names, buffers and nil. EOF does
not add an ISO-2022 reset or an unused UTF-16 signature. Regressions:
`qa_process_network_eof` and `tests/network_eof.rs` (owned IPv4/IPv6/Unix
sockets, actual kernel EOF, receive continuity and descriptor closure).

Deleting a TCP or Unix listener drops its backend before the deletion
sentinel, even when Lisp keeps references. Repeated deletion must not close
a recycled descriptor or affect a replacement listener. GNU leaves a Unix
socket's filesystem pathname on explicit deletion: clear the backend's
cleanup path before dropping it; callers unlink it before rebinding.
Regressions: `qa_network_listener_delete` and the listener-lifetime test in
`tests/network_eof.rs` (serialized descriptor-reuse checks).

The daemon runs `normal-top-level`, whose `server.el` startup happens after
initialization files and command-line actions. The background launcher
re-executes the same binary in a new session and waits on a private pipe.
`daemon-initialized` redirects the standard descriptors and signals
readiness after the listening socket exists. The headless command loop
services process callbacks and timers. TERM and HUP go through normal Lisp
shutdown hooks, including the server's socket cleanup. The macOS daemon
fixture uses a private socket to verify client evaluation and shutdown.

GUI-enabled macOS daemons start the interpreter while the main thread waits
for an AppKit request. Either a graphical frame or a synchronous clipboard
operation can require the event loop. Empty redisplay snapshots leave the
daemon without a window. Graphical client frames share an NS terminal whose
identity and parameters are independent of the startup text terminal.
Closing the last window leaves the server running. After closing a window
from the dispatch queue, post an AppKit wake event so the idle event loop
can release references to the closed window. `tests/support/daemon_gui.py`
checks new and reopened windows against the macOS window list.

On macOS, `emacsclient --tty` opens its own PTY in the CLI terminal
adapter. The runtime associates that device with a Lisp terminal object,
its parameters, and its foreground frame. Resize and input events apply to
that frame. The GUI-capable daemon shares this adapter and can serve text
frames before opening AppKit. Restore terminal modes and the alternate
screen when the last frame on a terminal closes. The two-PTY regression in
`tests/support/daemon_tty.py` uses GNU emacsclient and verifies terminal
identity, resize, UTF-8 editing, save, and cleanup across concurrent
connections. During evaluation, probe the selected PTY for `C-g` at the
regular quit checks and leave ordinary keystrokes queued for dispatch.
`tests/support/daemon_tty_quit.py` exercises a busy Lisp command and both
stages of interruption for a synchronous child. The command loop resumes
unfinished key sequences on their originating terminals. A `C-u` prefix
applies to the next command across a terminal switch, as in GNU Emacs.
Each attached terminal owns its input decoding, local function key, and
overriding terminal maps. Reads and writes use the selected frame's
terminal. Unwinding a binding restores the terminal that owned it when
the binding began, even if Lisp selected another frame before unwinding.
Seed each input decoding map with the terminal's terminfo capabilities.
Pass the raw escape sequences through the editor's key lookup so Lisp can
replace even the default arrow and function-key bindings.
When the terminal enables bracketed paste, assemble the whole paste before
dispatching it. Decode its bytes with the originating keyboard's coding
system and deliver an `xterm-paste` event so Lisp can honor the kill-ring
preference. Incremental search treats the pasted text as one yank.
Search-ring entries retain the case-fold and regexp-function settings for
recall. An ordinary exit records the search string even when it has no
match. Repeating a nonempty match starts at its boundary, so adjacent
matches remain reachable. Pass complete key prefixes back to the command
loop when they cause incremental search to exit.
`C-z` on an attached terminal suspends that client and its display while
preserving the frame and connection. Restore the current cooked settings
before suspending again and apply the terminal's new size when resuming.
On a graphical frame the same command toggles native minimization.
For a foreground `-nw` session on macOS, restore the shell's screen and
termios before requesting job-control suspension. Reenter raw mode and
update the frame to the current terminal size before running the resume
hook. Expose `/dev/tty`, the terminal type, live dimensions, and terminfo
color capabilities to Lisp. Read the erase character from cooked termios
at startup and again after a resume. The private-PTY fixture
`tests/support/local_tty_suspend.py` checks those values, the initial
Backspace mode, and the restoration of the shell's new erase setting.
Changing the output buffer size temporarily suspends and resumes the
device and runs both Lisp hooks. During this resize the server keeps
emacsclient running. An asynchronous job-control stop at that point can
arrive after the device resumes and leave a later `C-z` stuck. Each tty
owns its output buffer. Explicit `send-string-to-terminal` writes flush
the pending bytes in order.
While Lisp owns the foreground tty, poll for `C-g` at quit checks and
retain pending keys in their original order. The evaluation case in
`tests/support/sync_process_quit.py` interrupts a running Lisp form and
reads the ordinary keys typed before and after the quit.
The foreground tty uses the same byte decoder and terminfo capabilities
as an attached tty. Run `tty-run-terminal-initialization` after user
initialization and before command-line actions. The private-PTY
`tests/support/local_tty_setup.py` verifies `tty-setup-hook`, an overridden
arrow key, bracketed paste into the visited file, and terminal restoration.
The foreground terminal waits for input with `select` on Darwin's
controlling tty alias. Redraws follow editor activity and terminal change
requests. The fixture checks that the screen stays quiet after those events.
The command loop and `read-key-sequence` share the key translation maps.
A Lisp translator receives the prompt and the dynamically bound
`current-key-remap-sequence`. Keep the raw input available separately from
the command's translated keys and resume a translated prefix with the next
key. An empty translation consumes input, including an xterm reply that
arrives after synchronous terminal initialization. Regressions:
`qa_input.el` and `tests/support/local_tty_setup.py`.
Build terminal input and display byte tables from the runtime charset
codec for ASCII-compatible single-byte codings, Shift JIS, EUC-JP, and
ISO-2022-JP. Keep ISO-2022-JP designations separate from ANSI key sequences.
Reset display output to ASCII before sending terminal control codes. Preserve
terminal control sequences and paste payloads. Lay out a buffer character
that the display encoding cannot represent using its Unicode escape before
writing the encoded screen. The local PTY fixture switches input and display
between Latin-1, Latin-9, Shift JIS, EUC-JP, ISO-2022-JP, and UTF-8. The
two-client fixture uses ISO-2022-JP and UTF-8 at once before closing either
terminal.

Accepted TCP/Unix connections are registered before callbacks. Invoke
`:log` with the listener, accepted process and `accept from HOST\n`, then
read the accepted process's current sentinel and send `open from HOST\n`.
Copy the listener's property-list cells for each accepted process so setting
a property on one client cannot change the listener or other clients.
Callbacks run without process borrows; log may replace functions, read
input recursively, or delete either process. Deletion does not suppress
the subsequent open notification; a log error propagates and stops it.
Unix uses `-` for HOST; IPv6 preserves GNU's uncompressed native-word
spelling. Regression: `qa_network_accept_callbacks`.
Keep the constructor's log function in `Proc.log` and include it in
`Proc::gc_values`; changing a returned contact list must not replace it.

`Proc.buffer_object` is the canonical Lisp buffer reference and is included
in `Proc::gc_values`. It survives `BufferSet` unlinking the killed buffer;
`Proc.buffer` remains the operational id used by live-buffer I/O lookups.
Constructor attachment and `set-process-buffer` update both, while nil
explicitly releases the reference. Network/pipe/serial setters also update
the contact plist's `:buffer`, independently of the canonical slot. Marker
detachment still follows buffer death. Regressions: `qa_process_buffer_identity`
(GC, dead attachment, name reuse, deletion, contact mutation) and the promoted
check in `qa_process_defaults`.

`set-process-window-size` checks PROCESS first, then HEIGHT/WIDTH as unsigned
16-bit integers (including exact bignum range errors). It applies TIOCSWINSZ
to the process input descriptor, which is a child's output-side fd; using
the separate tty fd would incorrectly succeed on input-only PTY connections.
Return t on ioctl success and nil for non-terminals, network processes or
closed descriptors. Pixel fields are zero, matching GNU sysdep.c.
`qa_process_window_size` reads real child terminal geometry for ordinary and
mixed pipe/PTY connections, repeated resizes and both dimension boundaries.

IP contact addresses come from the socket's real local/peer endpoints,
including after DNS resolution. Synchronous and asynchronous clients both
honor the requested address family. Accepted connections copy the listener's
creation plist and override server/host/service/local/remote; the reported
service is the peer port. Preserve the original hostname for outgoing clients.
`process-contact` with t returns the stored plist, matching GNU's shared-data
identity. Unix addresses are unibyte strings from a zero-initialized sockaddr
and its bounded reported length; retain anonymous/abstract embedded NUL bytes.
Retain Unix accept's peer address before callbacks or a fast disconnect;
accepted descriptors remain close-on-exec. Outgoing Unix remote information
keeps the actual connect pathname spelling, including symbolic links.
Regressions: `qa_network_contacts` and kernel endpoint checks in
`tests/network_eof.rs`, including simultaneous IPv4/IPv6 listeners for DNS.

## Process coding (`process/coding.rs` + `builtins/coding_stream.rs`)

Asynchronous child, pipe, TCP, Unix and datagram I/O uses the shared
string/file codecs. Constructor coding names are validated before creating
OS I/O; `set-process-coding-system` validates both directions before changing
either. Accepted network processes inherit the listener's coding names with
fresh decoder/encoder state. Separately buffered stderr uses its own default
coding, matching GNU's separate stderr process.

The stream layer retains only incomplete character/EOL bytes and finite
ISO-2022 designation state. UTF-16 signatures are emitted once per encoder
run. Unibyte sends bypass character conversion while preserving EOL
conversion; they reset encoder state even when empty. UTF-7 and HZ keep GNU's
Lisp converter behavior per read, with only their underlying UTF-8 framing
carried between reads.

Conversion hooks run outside the process's RefCell borrow. Codec state and
coding names are stored before post-read hooks or filters can reenter I/O.
Filter strings retain byte kind and charset properties; default insertion
maps raw bytes into multibyte buffers' eight-bit characters. Flush pending
input at natural EOF before the terminal sentinel, including the incomplete
character rule for empty datagrams.

Regressions: `qa_process_coding.el`, existing coding/network QA, and the
`coding_stream` boundary/state unit tests.

Synchronous `call-process` and `call-process-region` share the same codecs.
The call-process coding rule is consulted once for argument encoding and
output decoding. The region input rule is separate. Unibyte destinations
keep input octets and apply the requested EOL conversion. Standard output
and error redirected to files bypass decoding. Region input uses a private
temporary file so a child can write output before reading its input.
Regression: `qa_sync_process_coding`.

Synchronous children run in their own process group. A numeric destination
returns immediately and uses a child reaper without registering a Lisp
process object. A foreground wait drains output and checks for C-g. Merged
stdout and stderr use one pipe to preserve write order. Buffer destinations
decode and insert output in blocks, retaining incomplete characters and EOL
sequences across reads. Interactive `DISPLAY` requests redraws during the
wait. A quit preserves output already inserted in the destination buffer.
The first interrupt sends SIGINT to the group and waits. A second interrupt
kills and reaps the group. Ordinary input remains queued for the editor.
Normal exits return numeric status and signal exits return the host signal
description. Regressions: `qa_sync_process_control`, the PTY control-g and
redisplay integration tests, and the AppKit redisplay integration test.

The Lisp `redisplay` primitive runs due timers and requests a frontend repaint.
Explicit repaint runs pre-redisplay hooks, updates native menus, and dispatches
window changes before drawing. It preserves the echo area and skips repainting
while a keyboard macro is executing. A redraw requested from a pre-redisplay
hook is covered by the repaint already in progress.
On a macOS tty, explicit repaint also drains pending screen output using
the terminal's bounded writable wait. This delivers the new screen before
scripts that exit directly after `redisplay` restore the tty.

`process-send-region` resolves PROCESS before validating START/END.
Both positions accept integers and live markers (including markers from
another buffer); bounds use the current buffer's accessible BEGV..ZV.
Range errors preserve the source buffer and original endpoint order and
marker identities. Wide bignums are range errors after both argument
types have been checked. Valid regions retain byte kind and text
properties through `buffer-substring`; endpoints are never clamped.
Regression: `qa_process_send_region` (marker, narrowing and wire checks).

Process filter/sentinel dispatch binds `inhibit-quit` and `last-nonmenu-event`
to t and restores the interrupted current buffer if it survives, without
restoring point. The scope includes decoding hooks, default insertion/change
hooks, separate stderr and decoder tails. Match registers use GNU search.c's
lazy save on first search, including predicate/failed searches. Recursive
callbacks additionally unwind a marker-based copy after restoring the lazy
snapshot; a simple per-callback clone gives different observable registers.
The asynchronous flag and saved registers travel with each coroutine and
reset on image restore. GNU's manual search-state cleanup runs only on normal
return; throws still unwind dynamic bindings and the saved buffer. Regression:
`qa_process_callback_context` (41 GNU-verified checks). Zero-count buffer
searches validate bounds in GNU's backward direction and record an empty
match at point; invalid bounds fail before touching asynchronous match data.

Filter/sentinel function calls install GNU's internal error catch when
`debug-on-error` is nil on entry. Report caught errors through the current
`command-error-function` with the full condition, contextual prefix, and
private signaling-function value; register the catch before offering signals
so outer `handler-bind` observers do not intercept them. GNU's C `Qerror`
catch tag covers all signal conditions, including quits and non-error
conditions; reporter failures, throws and exits propagate. Successful reports clear
quit flags, re-inhibit quit and honor `process-error-pause-time` while pumping
timers/processes. Decoding and the fast default-insertion path stay outside
this function-call catch. Signaling-function metadata is coroutine state and
resets on image restore. Regressions: `qa_process_callback_errors` (33 GNU
checks), `tests/process_callback_errors.rs` (fresh normal/source CLI runs).
The default batch reporter exits through the real `kill-emacs` path. Batch
exit hooks use `safe_run_hooks`' internal catch, report/remove failed hooks,
and continue later hooks; interactive exit uses GNU's timed-query wrapper.
The default reporter validates context strings and prints minibuffer quits
without exiting, including GNU's batch stdout/bell behavior.

`Flow::Signal` owns a `Signal` packet containing the one Lisp condition
object and its cached error-conditions list. Preserve the object across
`handler-bind`, interpreted/byte-code `condition-case`, process reporters,
native pending errors, and thread error storage; never reconstruct a cons
from separate symbol/data fields. `(signal CONDITION)` retains CONDITION
itself. Handler and cleanup mutations to its car/cdr stay visible, while
clause selection uses the list captured at raise time. Replacing a symbol's
property does not replace that list; destructive edits to the list do affect
the ongoing search. Do not add an implicit match for the signal's symbol
when its error-conditions list omits that symbol. VM opcode failures offer
the packet before running unwind-protect cleanup, and native signaling uses
the same validated `signal` entry. Reader diagnostic enrichment updates an
unoffered packet's cdr in place. Regressions: `qa_signal_objects` (37 GNU
checks) and `qa_signal_native` (7 checks requiring actual native compilation).

Each signal also records its chosen condition-case scope and clause during
the initial handler walk, before cleanup. Later property/spec mutations do
not retarget that packet. Walk interpreted grouped clauses, VM clauses and
native catchers in dynamic order with handler-bind observers; an observer
temporarily hides both itself and all inner conditional scopes. Keep the
original interpreted clause objects, rather than rereading a caller-mutated
handler list. GNU interpreted evaluation retains the last :success clause;
the GNU byte compiler retains the first. New exits from cleanup choose a
fresh destination while the appropriate old catch scopes are still active.
VM unwind records return errors instead of discarding them, and unwinding
proceeds to each handler's saved depth before that handler is removed.
Binding restoration continues after a failing unlet watcher; later cleanup
failures take precedence. Track a varbind entry even if its let watcher
signals after the specbind was pushed, and clean up partial dynamic argument
bindings on setup failure. Regression coverage: `qa_vm_unwind` (57 GNU
checks) and `qa_signal_targets` (24 GNU checks), including interpreted/VM
controls, nested jumps, scope restoration, observers, GC and thread switches.

`signal-hook-function` runs for caught signals too, before error-name
validation, condition-list lookup, handler-bind observers and catcher
selection. Hook errors/throws replace the original signal; hook changes
to error-conditions affect that signal's selection. Keep the originally
selected name even if the shared condition's car changes in the hook.
`(signal nil CONDITION)` with a cons uses GNU's memory-full path, sharing
CONDITION and skipping this hook; other nil names become `error`.
Regression: `qa_signal_hook` (19 GNU checks).
Error callbacks reserve evaluation depth through GNU's max_ensure_room
protocol: 20 levels for signal-hook-function, 200 for handler-bind, capped
by lisp-eval-depth-reserve. These internal updates do not notify watchers.
Restore the old limit and return the callback's net limit changes to the
reserve on normal and nonlocal exits. Deliver a depth-limit signal before
decrementing the failing eval's depth. Regression: `qa_signal_room` (5 GNU
checks), including the former nonterminating caught-error hook.

Only cons forms consume eval depth; funcall/apply boundaries, native calls
and Bcall consume their own level. Host call frames participate too, so
fresh CLI budgets agree with GNU. Bcall reports GNU's generic nesting
error, while eval/funcall report excessive-lisp-nesting with the failing
depth. Autoload retry reuses its original call's level and displayed name,
including when compatibility loading returns a hidden definition.
Dedicated VM primitives call the canonical C subr without another depth
entry, function-cell lookup, advice or artificial call frame. Build this
registry from all subr sets, including editor/buffer primitives, and map
string=/string< to string-equal/string-lessp. Regressions: qa_call_depth
(12 GNU checks, run through fresh normal/source CLI with a watchdog) and
qa_native_call_depth (3 checks using actual native code).

Pending quits use the Lisp quit-flag value, including dynamic/alias bindings;
the host boolean is only an incoming request and is synchronized before use.
maybe_quit honors inhibit-quit, clears the flag without watcher notifications,
then gives kill-emacs priority over throw-on-input before signaling quit.
Check call/form entries before the depth guard, interpreted while after its
test, and native loop checkpoints. The VM checks every 255 backward branches,
sharing that counter for fast lexical-bytecode calls and reentering for
aliases/autoloads/dynamic calls; a caught exit resets it to 255.
Unbinding and unwind-protect temporarily hide pending quits. Preserve the
saved request unless a newer one replaces it; a failed cleanup abandons its
old saved request. Nonlocal exits retain this state across evaluator frames
and renew it at discarded handler boundaries. User cleanup runs with its own
normal binding scopes. Quit signals follow the ordinary observer/handler
protocol and abort minibuffers/macros like host cancellations.
Regressions: qa_quit_flag (48 GNU checks, normal/source boot), the pending
kill tests in exit_unwind, and native list/pending-connect quit tests.

Opcode 142 chooses a function action versus a legacy progn body when the
record is registered, using GNU FUNCTIONP without invoking Lisp advice or
autoloading. Preserve that choice if the function cell later changes.
Legacy nil/atom bodies do nothing and legacy dotted tails are ignored;
function actions still signal normal call/autoload errors. This includes
the empty unwind-protect generated by the compiler (#132), whose nil action
must not become a call to nil. Function predicates follow complete alias
chains rather than imposing a 64-hop cap. `eval_progn` follows Fprogn's
ordering: retain the form and next cdr before evaluating the form, while
reading that next cell's car when it is reached. Its internal atom/tail
tolerance does not bypass eval's proper-argument-list validation.
Regressions: `qa_unwind_legacy` (24 GNU checks), `qa_progn_traversal`
(21 checks), and the existing empty compiled unwind check in `qa_eval`.

An accepted `Flow::Exit` latches a shared interpreter exit status. Evaluation,
application and signal delivery thereafter propagate that same status without
executing Lisp cleanup, unlet watchers, sentinels or later forms. This is
global to cooperating threads, and is reset with other execution state on
image restore. Interactive `kill-emacs` also returns the uncatchable exit;
front ends observe `quit_editor`. Hook throws/restoration errors before
acceptance still abort shutdown and permit ordinary cleanup. `safe_run_hooks`
must propagate its binding-restoration failures rather than discard them.
Implicit batch termination uses the real kill path so a failed hook cannot
skip later hooks. Normal completion calls the public kill-emacs cell with t,
honoring advice and replacements; fatal/pending exits call the C primitive.
If a replacement returns, run normal-top-level's startup/term/window hooks
through the public run-hooks function, respecting inhibit-startup-hooks at
both GNU checkpoints, then enter the nonterminal batch event loop. Queued
commands and timers remain live without reading redirected stdin as commands.
The command-loop top-level catch then exits batch mode through the C primitive;
the startup top-level catch instead proceeds into the command loop.
Command errors reach command-error-function before post-command-hook; restore
the input/output and quit state before the next command.
Removing failed hooks uses normal variable setters and
propagates watcher failures before accepting shutdown. A default function
reached through a local `t` is removed from the default, preserving local
entries; alias bindings follow the same rule. Batch string exit arguments
do not print diagnostics. Regressions: `tests/exit_unwind.rs` (normal/source CLI,
GNU comparisons, actual native entry, worker exit and interactive host).

All hook runners share GNU's live cons traversal: read each cdr after its
callback, retain the original list across binding replacement, and accept
bare `(lambda ...)` functions and dotted list tails. A `t` fetches the
current default at that position; nested default-list `t` entries are
skipped. This also applies to safe hooks and before/after-change hooks.
Regression: `qa_hook_traversal` (16 GNU-verified checks).

Executable entry saves the pristine OS argv before parsing. `kill-emacs`'s
RESTART checks the original executable's existence (F_OK, not X_OK) before
shutdown hooks; resolve PATH and symlinks once, keeping the original argv[0]
for error messages. Only accepted shutdown records the process-wide request,
so an inner exit from a hook wins and an aborted restart cannot arm a later
normal exit. All CLI/front-end exits consume that request after terminal/UI
resources have been released. Unix restart uses execvp, retaining the PID,
OS environment and ignored signals, rather than the mutable Lisp argv or
process-environment. Failed exec reports errno and keeps the original exit
code. Quote validation errors through error_q without translating argv text.
Regression: `tests/restart.rs`, including disposable GNU copies and real PTYs.

Batch output uses the process C stdout buffer. Printing does not flush it;
flush-standard-output, terminal output and minibuffer prompts flush explicitly.
Successful exec discards unflushed piped output, while ordinary exit flushes it.
Batch minibuffer input shares C stdin's getchar cursor. Construct each line
like alloc.c make_string: all sequences must be canonical Emacs UTF-8 (including
surrogates/Mule) to select multibyte storage; any invalid sequence keeps the
entire original line unibyte. Locale coding and last-coding-system-used are
unaffected. Keep the Lisp string object through the minibuffer/read/completion
wrappers, including interning, so representation flags are not lost in a Rust
String conversion. Keyboard readers wait for queued events/timers rather than
consuming stdin; key sequences continue through active prefix maps. Interactive
c/k/K use this event path (K returns a vector), while e takes parameter events
from the supplied KEYS vector. read-key-sequence does not apply the character
readers' inhibit-interaction guard. Regressions: `tests/batch_input.rs` and the
existing CLI/character-output suites.

## Process input pause (`crates/runtime/src/lisp/process.rs`)

`stop-process` inhibits reads/accepts for every network backend, including
Unix streams, TCP/Unix listeners and TLS. Connect completion still runs;
stopping input preserves writes, queued kernel bytes and decoder state.
Repeated stop must retain the first pre-stop status so one continue restores
the connection/listener. Keep this separate from `filter=t`, whose listener
exception still accepts peers; do not suppress buffered output from real
OS-stopped child processes. Regressions: `qa_network_stop` and the stopped
stream kernel peek test in `tests/network_eof.rs`.

The canonical `filter=t` stops descriptor reads, including pipe, local,
TCP/TLS and serial input. Listening servers still accept connections;
their accepted peers inherit the filter. Child exit notification and
separate stderr keep progressing while stdout is paused. A targeted
`accept-process-output` waits for stdout; a global wait also counts stderr.

`poll_proc` dispatches a single read before the next read, so callbacks
can pause, delete or recursively wait without consuming later chunks in
advance. Each turn is bounded, stdout/stderr priority alternates, and the
datagram path retains its own packet bound. Exited paused children discard
unread stdout and decoder tails; reported terminal processes cannot flush
the same tail again after the filter changes. Regression:
`qa_process_filter_pause` (24 GNU checks, including 50 KB pause/resume).

`accept-process-output` waits indefinitely only when PROCESS is specified
and both SECONDS and MILLISEC are nil/omitted. PROCESS=nil without a timeout
polls immediately; an explicit zero in either time argument is finite.
Dead targets return immediately. The wait keeps timers and cooperative
threads progressing, respecting JUST-THIS-ONE's fixnum timer inhibition.
Polling other processes excludes the already-polled target so output
cannot be consumed there with its return value discarded. Regression:
`qa_accept_process_wait` (timers, threads and a queued-output race).

Large `accept-process-output` timeouts use elapsed floating-point
accounting, never unchecked Duration/Instant construction. The effective
wait is bounded by the next active ordinary timer (unless inhibited);
child-exit notifications also force one nonblocking turn. Large effective
waits are validated with the host's `pselect` on an internal ready,
close-on-exec socket, so validation never sleeps or consumes process data.
OS failures signal `file-error` with `Failed select` and the actual errno.
This preserves timer-before-error ordering and platform-specific limits.

Nonpositive or NaN `sleep-for`/`sit-for` durations return without entering the
timer/event pump or yielding a worker. The boundary is applied after combining
seconds and optional milliseconds; positive totals retain the existing timer,
process and thread pumping. `qa_timer` pins zero/negative totals, millisecond
cancellation, positive controls, and a queued timer firing on the next wait
(#290).
Listener targets return without selecting; stopped connections retain
their select-timeout validation. Exit notifications bound only one turn.
Regression: `qa_process_timeout`, plus CLI catch/exit/notification checks.
The headless entry point propagates unexpected interpreter-worker panics
after worker cleanup, instead of silently reporting exit status zero.

## External libraries (`crates/runtime/src/lisp/dynlib.rs` + builtins)

GNU C extension modules use `crates/runtime/src/lisp/module.rs` and the
ABI in `include/emacs-module.h`. Each native invocation has its own local
value handles and pending signal or throw. Global references belong to the
interpreter. Keep initialized library code mapped even after a failed init,
since earlier callbacks and module-owned workers can still be live.
User-pointer and function finalizers are deferred until collection. Portable
images reject live module objects and references. The integration test in
`tests/dynamic_modules.rs` builds separate C libraries and optionally runs
the same Lisp fixture under the executable named by `GNU_EMACS`.

`--module-assertions` tracks live C interfaces on each Lisp stack and checks
them before accessing their private state. The diagnostic mode keeps public
vtable addresses unique for the process lifetime. Returning from a call
releases its local Lisp references. Repeated global references to the same
object share a reference count. The integration test exercises both modes and
checks the diagnostic for freeing a local handle as a global reference.

Optional GNU libraries are dlopen'd at runtime (`dynlib::Library`):
`libgnutls` (crypto + TLS sessions, `crates/runtime/src/lisp/builtins/gnutls.rs` —
TLS I/O routed inside `crates/runtime/src/lisp/process.rs`), `liblcms2`
(`lcms.rs`), `libdbus-1` (`dbus.rs`), kqueue file-notify
(`filenotify.rs`). Features (`lcms2`, `dbusbind`,
`file-notify`) are provided only when the library actually loads;
`register_extlib_features` re-runs installs after the dumped
`features` list is restored.
The Lisp library `gnutls.el` provides the `gnutls` feature when loaded.
`gnutls-available-p` reports capabilities of the loaded native library.
`libgnutls-version` records its encoded version, or −1 when it is unavailable.

D-Bus event flow: incoming messages are turned into `(dbus-event
BUS TYPE SERIAL SERVICE DESTINATION PATH INTERFACE MEMBER HANDLER
&rest ARGS)` and dispatched *synchronously* through
`special-event-map` (`filenotify::dispatch_special_event`), with
`last-input-event` set first — the remacs stand-in for GNU's
`kbd_buffer_store_event` + `read_char`. The pump runs inside
`sleep_firing_timers` (`sleep-for`/`sit-for`) and inside the timed
`read-event`/`read-char` path (`SECONDS` argument → pump until the
deadline, nil on timeout, never touches batch stdin — GNU parity).
No libdbus watches are used; `dbus_connection_read_write(0)` +
`pop_message` polling is enough.

Gotchas: libdbus `DBusDispatchStatus` is `DATA_REMAINS=0,
COMPLETE=1` (easy to invert); `gnutls_free` is a data symbol holding
a function pointer; `gnutls_x509_crt_fmt_t` DER=0/PEM=1. A
`(:basic-type x)` Lisp list is an *array* of that type in GNU
semantics, not a scalar — plain fixnums already map to `uint32`.

Verified end-to-end: real session-bus `dbus-call-method` sync/async,
method/signal registration and self round-trips, error replies →
`dbus-error`; TLS 1.3 HTTPS fetch through `open-network-stream`
`:type 'tls`; kqueue file+dir watches; LCMS color math vs GNU.
Regression suite: `tests/extlib.rs` (9 tests, ~6 min — every `ev()`
pays the ~30 s prelude; live-bus D-Bus tests live in `tests/dbus.rs`
and skip when `DBUS_SESSION_BUS_ADDRESS` is unset). kqueue note:
`NOTE_WRITE` only fires on a real write() — `write-region` over an
empty point range is a no-op and produces no event.

## NS/macOS GUI (`crates/runtime/src/lisp/builtins/nsgui.rs`)

NeXTstep primitives bridge to AppKit/Foundation via dlopen'd
`libobjc.A.dylib` + `objc_msgSend` (Objc function table kept alive in
a `OnceLock`; the AppKit dylib handle is stored in `Objc::_lib` so
pointers stay valid). `AXIsProcessTrusted` comes from a separately
dlopen'd ApplicationServices (`mem::forget` keeps it mapped —
one-shot, process-lifetime). Headless-capable subrs really call
AppKit: `ns-font-name`, `ns-list-colors` (all NSColorLists, GNU's
<7-char/PANTONE filter + `framep` arg check),
`ns-process-is-accessibility-trusted`, `ns-block/unblock-system-sleep`
(`NSProcessInfo beginActivityWithOptions:` — the activity object is
autoreleased, so **retain it** before the pool pops; passing the raw
token to `endActivity:` used to crash), `ns-badge`,
`ns-request-user-attention`, `ns-progress-indicator`,
`ns-list-services`. GUI-only entry points signal GNU's exact text
`Window system is not in use or not initialized` (macro
`winsys_fn!`) — matching the NS reference build in batch.
`x-open-connection` attaches a named NS terminal to the AppKit frontend,
including in the headless phase of a GUI-capable daemon.
`x-close-connection` validates the display and queues the selected
frame's shutdown event. With an AppKit frame, the Lisp binding for
`ns-power-off` normally runs `save-buffers-kill-emacs` after the primitive
returns nil. A daemon's initial text frame receives the untranslated event.
`x-display-list` reports that connection. `x-create-frame` constructs a
native frame on it and applies explicit parameters and the global frame
defaults. The higher-level `make-frame` runs the creation hooks and
applies the inherited and window-system defaults. Batch calls to
`x-create-frame` signal `Nextstep windows are not in use or not initialized`.
Display queries accept a live frame, terminal, or registered display name.
The NS pixel dimensions cover the desktop. The millimeter dimensions
use the primary screen's pixel-to-millimeter ratio. The low-level NS
queries also work after opening the display during daemon startup.
Monitor records use AppKit's names, work areas, and physical dimensions,
with the primary screen first and the live frames on each screen in
the corresponding `frames` list. An open NS terminal can report monitors
before any frame exists.
AppKit enumerates installed faces for the font listing and matching
functions. `x-list-fonts` returns XLFD names that `set-frame-font` can
apply. `open-font` reuses live objects for the same entity and pixel size.
It can open a larger size when the requested size yields no useful metrics.
`close-font` drops the object from reuse while preserving its properties.
`font-info` and `query-font` report Core Text metrics. `font-has-char-p` checks glyph coverage
in the selected font. `font-get-glyphs` measures glyph codes, advances,
and bearings for strings, vectors, and buffer regions.
On AppKit, `font-at` returns an opened font object with the resolved face
and native metrics. A character outside the face's coverage can use the
system's Core Text fallback font. The returned font works with
`font-get-glyphs`, `font-info`, and `query-font`.
`font-variation-glyphs` reads OpenType variation mappings from the opened
Core Text font. For a font that can resolve Adobe-Japan1 CIDs through
AppKit and lacks a variation subtable, it uses the bundled Unicode IVD
mappings. `tools/gen_adobe_japan1_ivs.py` regenerates that data from the
Unicode file identified in `etc/ADOBE-JAPAN1-IVS-LICENSE`.
`composition-get-gstring` measures unshaped glyphs in the opened font
and uses the character width table for terminal or unmapped glyphs.
`font-shape-gstring` uses Core Text to resolve ligatures, combining
marks and right-to-left runs. A Core Text run that needs another font
leaves the shaping request unresolved. The runtime caches successful
shapes by font and characters until `clear-composition-cache`.
`set-frame-font` also accepts native font objects
and font specifications. The daemon can query these metrics as soon as
its NS terminal opens, including during construction of a new frame.
NS frames size their text area in the opened font's column width and
line height. The initial frame defaults to 80 columns by 36 lines and
uses the configured geometry after early init and NS option processing.
AppKit window sizing adds the frame border, fringes and scroll bars to the
requested text size. Lisp reports text pixels, native pixels and total
cells from that geometry. AppKit displays the tool bar outside the
drawable view. The UI thread receives the active tool-bar buttons and
routes their commands back to the frame that owns the tool bar.
Modified clicks use the NS mouse modifier settings and resolve the
resulting key through the active tool-bar bindings. `read-event` returns
the `tool-bar` prefix followed by the parameterized click.
`frame-geometry` uses AppKit's title and tool bar dimensions, which depend
on the macOS SDK linked into the executable.
The `fullwidth`, `fullheight` and `maximized` modes fill the corresponding
axes of the current screen's usable area. Hiding the tool bar keeps the
outer frame size and changes `fullheight` to nil or `maximized` to
`fullwidth`. Restoring an axis uses its size before zooming.
An initial geometry query can create an unmapped AppKit frame so its
decorations are available during startup. While a resize is queued, Lisp
reports the requested viewport with the measured decorations, and the
frontend retains the request past intermediate AppKit resize events.
The native resize carries the request generation back with its measured
viewport, including when AppKit constrains the requested size.
The command loop uses the layout for the requested viewport until AppKit
acknowledges its generation. Changes to vertical scroll bars use the
standard pixel resize rules to preserve the split tree and frame text width.
Lisp frame resize requests use the same calculation for character
dimensions and explicit text pixels.
Changing the default font preserves the number of text columns and lines.
The `set-frame-font` KEEP-SIZE argument rounds the old text dimensions to
the nearest whole cells in the new font. Borders, fringes and scroll bars
preserve text pixels when their parameters change. When
`frame-inhibit-implied-resize` inhibits the change, the native size is
preserved. A fixed-size font change keeps the minibuffer's pixel height
and recomputes the root window's cell counts with the new font metrics.
The visible AppKit view applies the runtime's viewport request through
the same path as explicit resizing.
An NS frame can own a minibuffer, use its root window as the minibuffer,
or borrow a minibuffer from another NS frame. Borrowing leaves the
window in its owning frame's layout and prevents deleting the owner
while it is shared. A read shows and selects the owner for input, then
restores the calling frame and window. Deleting the default owner
selects another local minibuffer, preferring a minibuffer-only frame.

Incoming macOS Services use the AppKit provider registered by
`crates/gui/src/lib.rs::register_native_service_provider`. The service
messages are declared in `packaging/macos/Info.plist`; all four use
`requestService:userData:error:` and distinguish `open-selection`,
`open-file`, `mail-selection`, and `mail-to` through `NSUserData`. Build
`target/fast-dev/Remacs.app` with `makers bundle-macos` so Launch Services can
read the `NSServices` declaration. The signed bundle carries its Lisp, Info
and data trees in `Contents/Resources`. The macOS relocation regression in
`tests/embedded_libraries.rs` checks the installed paths from a separate cwd.

The primary view receives the selected frame ID with its initial size. Its
first geometry event releases the logic thread to evaluate startup arguments.
During AppKit launch, matching document notifications for argv operands are
discarded because the CLI already processes them. Subsequent Finder document
requests are delivered normally. The opt-in `macos_window_renders_and_reaches_the_command_loop`
test exercises this path and the exit status of a timer calling `kill-emacs`.

AppKit and the terminal install their input reader and apply the initial
frame size before running `early-init.el`, `before-init-hook`, the user init
file and `after-init-hook`. A fresh NS session enables the tool bar, right
scroll bars, and cursor blinking before user initialization. Respect
`--basic-display`, `--no-blinking-cursor`, and restored image settings.
The AppKit-capable daemon sets the default tool bar and cursor modes while
headless. NS `make-frame` merges explicit parameters, inherited parameters,
window-system defaults, and global frame defaults, in that order. Ordinary
sessions and the daemon use the same creation hooks and face setup.
Ordinary AppKit startup uses GNU's `x-handle-args` before the user init
file. The resulting size, position, title, colors, and font apply to the
initial frame. Screen-edge positions use the requested frame dimensions
when AppKit still has a queued resize.
The NS tab bar reserves the requested line height when enabled and uses
the measured tab rows and their face boxes after redisplay. Measurement and
redisplay wrap the same propertized captions at the native frame width
inside the internal border. Glyph positions also define tab command regions,
so a caption can remain clickable on consecutive rows. The realized height
affects the text area and window offsets within the native view. The
minibuffer keeps its own pixel height when the root window gets shorter.
`tab-bar-height` measures the tabs in lines or pixels, and
`force-mode-line-update` refreshes a frame's cached tab-bar contents.
The native tab bar uses the Lisp keymap formatter so
`tab-bar-auto-width` applies to the visible captions. In graphical
frames, `buffer-text-pixel-size` measures the requested buffer's faces,
display strings, stretch spaces, and images through the selected
window's font metrics. Relative stretch widths use the original character's
advance. Stretch heights and ascent contribute to both sides of the row's
baseline. The buffer does not need to be displayed for `string-pixel-width`
to measure it.
On AppKit, `window-text-pixel-size` uses the same font and display data
for ranges in visible buffers. A range starts at its pixel offset
within the display row, preserving tab stops and face box boundaries.
For character wrapping, a tab split at the right edge carries its
remaining advance into the continuation. When measurement starts within
a continued line, it uses the screen row's source start and measures
the range from there with the caller's pixel limits. If a carried tab
leaves no room for the continuation prefix, the row scan advances to
the following logical line.
Both pieces of a split tab map back to the same buffer position for
mouse input. The cursor uses the continuation piece when it is visible.
Word wrapping includes each tab's advance at the current pixel offset
when deciding whether a word and its trailing separators fit.
Bidirectional rows resolve tab stops in visual order using the same
shaped glyph advances that are used to draw the text.
The tab's face supplies its space advance and glyph metrics. When a
tab splits across rows, position queries use the iterator's row height.
AppKit `vertical-motion` uses the painted row to find the starting
point and carries a split tab's remaining width into screen-row motion.
On bidirectional tabbed rows, a supplied starting column sets the
initial horizontal coordinate while tab stops still account for the
width of preceding continuations. A requested target column is
resolved in visual order after the vertical move.
For tabbed rows with word wrapping, the supplied starting column also
affects the measured width of the next word and its trailing separators.
Mouse coordinates below the displayed text are measured from the
end-of-buffer glyph.
AppKit frames derive their canonical rows from the viewport and default
font. Each window tracks the heights of its displayed rows for pixel
scrolling. Splits allocate native pixels before assigning character
units, and window edges use the resulting positions and decorations.
Window size queries read those same pixel bounds for total and body
dimensions and convert them to canonical units when requested.
Wrapped rows use the native body width after the margins, fringes, and
scroll bars are accounted for. A window without a right fringe reserves
a text cell for the continuation marker. Truncated rows can include a
partially visible glyph at the right edge.
A fresh AppKit frame starts with GNU's default colors and the system
fixed-pitch font opened at the platform's default size. Reverse video
uses the initial colors, then applies any explicit color settings and sets
the default cursor for the resulting background. Restoring a portable image
reconnects the frame to the NS terminal and retains its styles.
Fontset rules can target characters, ranges, scripts, or charsets. A frame's
local rules take precedence over the default fontset. Setting a frame's
`font` parameter to a registered fontset opens its ASCII font and selects
its rules. In that frame, `set-fontset-font` with a nil fontset updates the
selected named fontset.
AppKit registers the standard fontset and creates automatic fontsets for
opened fonts. The primary frame's startup fontset is registered after the
early init and command-line font settings are resolved. Frames using the
same automatic fontset share its rules.
The frame's `font` parameter holds the opened XLFD name. Explicit frame
settings keep the requested value in `font-parameter`. Changing the font
through `set-frame-font` clears that request as the default face supplies
the new font.
`fontset-info` snapshots the configured XLFD patterns by character range.
Its entries include fonts opened for the frame, and its extra slot exposes
the default fontset's patterns when inspecting another fontset.
`set-fontset-font` invalidates cached metrics, and `font-at`, graphical
redisplay, and pixel measurement use configured fallback families in the
same order when the primary font has no glyph.
AppKit filters fallback fonts by the fontset's representative characters
and languages, and follows the current language environment's charset order.
Changing that order invalidates the same font metrics.
Changing `font` on a live AppKit frame installs the opened font and updates
the default face and character-cell metrics. `font` reports the opened name
and `font-parameter` retains the Lisp value supplied by the caller. Invalid
requests signal before the face or frame metrics are updated.
`set-frame-font` resolves the font for each requested frame. A font
without a size uses that frame's existing size, and a font spec without
a family uses its existing family. When updating Custom, it records the
selected frame's font for new frames and runs `after-setting-font-hook`
after applying the change.
Changing the live default face's font attributes opens the resolved font and
updates the frame's font name, fontset, and cell metrics. An explicit face
font is validated before changing the face. Its unspecified style attributes
inherit from the current default face.
The default face's `:font` attribute holds the opened font object. When
Lisp supplies an existing font object, AppKit keeps that object's identity.
`font-put` validates standard properties on font specs and stores extra
properties on font specs, entities, and opened objects. Opening an entity
copies its extra property slots while preserving the Lisp values they hold.
`font-spec` parses font names and their XLFD or fontconfig properties.
Later entries replace earlier values for the same property.
`font-face-attributes` derives the family, point height, and canonical
styles from a name, spec, entity, or opened object.
`list-fonts` ranks preferred matches using the font selection order.
Native listings and `find-font` share cached entities. Sorting an unfiltered
listing updates its catalog order for later queries on the active display.
`font-match-p` checks font names and styles, size constraints, and the
font's support for a script's representative characters.
`font-xlfd-name` formats name fields from font specs and returns the stored
XLFD for native fonts. Adjacent wildcard fields can be folded, and the
optional long-name flag allows XLFD names beyond 255 bytes.
With a live graphical frame, setting the default face's font for all frames
or for new frames also supplies the font for later frames. Explicit frame
font parameters take priority. A size-only font spec inherits the current
family, and a spec with `:name` resolves that native font name.
New-frame face attributes override the frame's face spec when merged.
The initial AppKit frame also realizes default face styles configured by
early init, including height and weight, before it computes cell geometry.
Setting a new-frame font records its opened object and the resolved styles
in the defaults. Later style changes clear the corresponding constraint
from the stored font spec so the updated attribute is used on new frames.
`font-at` also opens the configured native font during startup before
the AppKit window is available.
`frame-list` puts newly created frames first, while `visible-frame-list`
returns visible frames in creation order. `next-frame` and `previous-frame`
cycle on the same terminal and honor visibility, minibuffer, and
`no-other-frame` parameters. Deleting the selected frame prefers a visible
frame on the same terminal and honors `delete-frame-choose-selected`.
Creating a frame on the local text terminal selects it and runs the frame
creation hooks. `tty-top-frame` identifies the frame displayed on a local
or attached terminal. `frame-focus-state` reports the top frame's focus
using that terminal's focus notifications.
On AppKit, frame ancestry follows `parent-frame`. Reparenting updates the
root of descendants. Closing a parent also closes its child frames and
honors `delete-before` dependencies before running the parent's delete
hook. A `child-frame` minibuffer is opened in its own child frame. Closing
its parent removes the minibuffer frame when it is unused, or makes it a
visible top-level frame for the remaining clients. `frame-live-p` returns
the window-system symbol for a live graphical frame.
AppKit routes input through `redirect-frame-focus` and records the target
in `last-event-frame`. `x-focus-frame` activates the requested AppKit
window, including a frame created in the current command.
`old-selected-frame` follows window-change
notifications. `last-nonminibuffer-frame` keeps the last ordinary frame
when a minibuffer-only frame is selected.
`undelete-frame` restores the frame's Lisp ID and window layout. A reused
Lisp ID identifies a distinct native window, so queued events for the
deleted window retain their original target.
`window-main-window` finds the ordinary subtree beside side windows.
Splitting beside a side window keeps the ordinary windows together under
their own parent.
New side windows can split an existing combination and inherit side
metadata when another slot is added on the same side. Buffer display
applies the requested row or column size and window parameters.
`window-deletable-p` checks frame visibility and minibuffer ownership via
`frame-deletable-p` for root windows, and resolves atomic windows before
applying the deletion rules.
`delete-window` calls a window's configured deletion function, protects
the main window, and closes atomic groups together. It applies
`delete-window-choose-selected` and updates the current buffer when
deletion changes the selected window.
`delete-other-windows` preserves protected windows, expands atomic groups
together and honors a window's configured handler. Its internal primitive
can expand a window within a subtree while keeping the other branches.
`window-list-1`, `next-window`, and `previous-window` share cyclic
window order and respect the requested frame and minibuffer scope.
The MRU, LRU, and largest-window queries use that scope when ranking
candidates. LRU prefers a full-width window when one is available.
`other-window` follows the same cycle, honors a window's configured
handler, and skips windows marked `no-other-window`.
`one-window-p` uses the same frame and minibuffer scope as `next-window`.
`walk-window-tree` and `window-with-parameter` visit the frame's tree in
pre-order, with optional internal windows and a minibuffer owned by that
frame.
`balance-windows` evens out horizontal and vertical combinations in the
requested subtree or frame. It reserves fixed sizes before distributing
spare pixels and reconciles the character grid with native pixel boundaries.
`window-resize-apply` validates the complete tree before applying the
requested pixel sizes and normal sizes. `window-resize-apply-total`
sets the character totals while preserving those native pixel boundaries.
`adjust-window-trailing-edge` moves the shared boundary between window
groups. It accepts pixel deltas and stops at the minimum window sizes.
`window-resize` and the interactive resize commands use the bundled Lisp
resize rules for nested combinations, fixed sizes, and available space.
Manual minibuffer resizing exchanges pixels with the root window and
preserves their combined height before reconciling the character grid.
AppKit divider clicks use the same bounds as divider painting and report
the owning window and the divider's Lisp event area.
The default vertical separator uses native window geometry, including
the mode line when a scrollbar occupies the window edge. Resizing
drags coalesce repeated stationary events so release reaches the editor.
AppKit pointer events use pixel boundaries for the body, fringes, and
margins. Text coordinates start at the text area's origin. Margin and
fringe events use the window's left edge and the body's top edge.
On native frames, `posn-at-x-y` converts its input to frame pixels
before finding the window and identifying its text or decoration.
Mode-line positions use the face's leading box edge and the native font
advances. The reported row includes the glyph-matrix rows reserved for
window decorations and partially visible text.
Native `pos-visible-in-window-p` reports text-relative horizontal positions
and the visible portion of vertically clipped rows. `posn-at-point` uses
those positions to return the full position record.
Native line-height queries use the selected window's glyph row or the
explicit window and line. Image rows and line faces contribute their
measured pixel height, and `window-line-height` reports bottom clipping.
Text rows also reserve the height of larger face fonts and the top and
bottom borders of a face box. Row offsets use each window's own heights.
`window-lines-pixel-dimensions` reports the rendered glyph extents and row
bottoms. It accounts for native font advances, tabs, images, the glyph at
the end of each line, face box edges, and the window's pixel scroll offset.
Body stretch glyphs use their resolved pixel advances in the AppKit text
layout. Their ascent and descent contribute to the rendered row height.
Position queries use those glyph advances to locate the source character
and its pixel bounds, including when a stretch covers several characters.
Bidirectional row dimensions use the paragraph direction and the native
advances of the visual edge glyphs. Native fallback fonts contribute their
ascent and descent to the row height.
Bidirectional position queries follow the visual glyph order. AppKit aligns
individually positioned right-to-left glyphs to the native text edge.
Runs with contextual glyphs and combining marks use the platform's shaping.
Native row measurement uses the shaped cluster advances and extents for
Arabic automatic composition. Mouse and cursor positions use the shaped
cluster boundaries and the paragraph direction. Line wrapping measures
Arabic clusters before choosing the row breaks.
If Arabic composition fails, redisplay retries from the next character in
display order. An uncomposed Arabic combining mark can occupy one pixel
even when its font reports a zero advance.
Native Hebrew rows measure composed clusters and give independent combining
marks enough width for their glyph bearings.
In a displayed native buffer, `find-composition` uses the active Arabic
and Hebrew composition rules for buffer text and strings. It reuses the shaped
glyph-string cache and preserves point and match data for buffer queries.
Native `font-at` reuses live font objects within a frame so repeated queries
can use the same glyph-string cache entry.
`find-composition` searches static composition properties in buffers and
strings. Detailed queries register component vectors and calculate their
column width. Portable images preserve the registered composition table.
AppKit lays out static compositions using each component's native glyph
metrics, including the offsets in explicit composition rules. Rendering,
row dimensions, pixel-size queries and caret positions use those same
advances and extents.
Tabs align to the next pixel stop after a composition. A composition can
consume a newline or occupy the last partially visible glyph of a
truncated row. Static compositions follow the display iterator's forward
scan, and vertical motion accounts for wrapping inside the source span.
Compositions on strings stay together when rendered through `display`,
line prefixes and overlay strings. The native row and pixel-size queries
use the same metrics for those glyphs.
Native display strings retain font extents and source positions through
replacement text, styled line prefixes and overlay boundaries. Range
measurements seat the start using the window's width before applying
X-LIMIT. Terminal wrapping compares window widths in frame columns and
reserves cells at the right edge for the active continuation glyph.
The effective display table can replace that glyph and its face. Visual
Line mode preserves the buffer's local settings across enable and disable,
and word boundaries can wrap without drawing a continuation glyph.
Truncated terminal rows use the display table's truncation glyph, with
`$` as the default. Horizontal scrolling places the glyph at the left
edge too. `vertical-motion` adds horizontal scroll to explicit target
columns and otherwise moves to the logical start of a truncated row.
It applies the target window's geometry to the current buffer, including
when that buffer is hidden. Explicit columns on a wrapped row include
the row's line or wrap prefix.
The supplied current column sets the origin for forward motion and
forward column searches. AppKit converts it to pixels using the frame's
canonical character width. Both renderers account for the part of a tab
that extends onto the next row. Batch execution still validates the goal
column and window, and ignores the current column.
`compute-motion` and batch `vertical-motion` share a character-cell
scan. It uses the target window's width and accounts for tabs, display
table vectors, overlay strings, invisible text, and selective display.
The scan checks the character after the requested position to resolve
which row owns a position at the continuation boundary.
The scan consumes static composition ranges and automatic glyph clusters
using the registered rules. Automatic composition uses the current
window's font or terminal encoding, and its callbacks preserve point
and match data. Boot loads the Unicode categories before registering
the default composition rules.
AppKit `find-composition` uses the active rules in buffers and strings.
Its range queries preserve the cached glyph string across repeated lookups.
Native pixel-size queries use the advance and height of each shaped
cluster, including when a window supplies geometry for a hidden buffer.
An explicit width limit can move the endpoint glyph to the next row.
If the iterator stays within a composed cluster with its start beyond
the width limit, the measured horizontal span can be negative.
Native redisplay shares the shaped glyphs and advance of each displayed
composition with the caret geometry. AppKit paints the glyph IDs using
the resolved PostScript face. At a continuation boundary, hit testing can
return the first source position of the next row while its caret stays
on that row.
Horizontally adjacent terminal windows reserve a separate column for the
vertical border. The effective display table can supply the glyph used
in that column independently of continuation and truncation glyphs.
Explicit terminal frame resizing reflows the root window tree and
minibuffer. Requested text height excludes the terminal's top bars.
The terminal's reported display size follows real resize requests,
while a pretend resize changes only frame geometry. A subsequent
physical terminal resize updates both. Redisplay clears terminal cells
outside a smaller frame.
Plain terminal text is wrapped in bidi scan order, and visual motion uses
the same source positions. Right-to-left rows align to the right and put
continuation and truncation glyphs at the left edge. Tab stops carry across
wrapped rows, and bracket mirroring follows the resolved bidi levels.
After a truncated row, a reordered run can start past the next logical
line beginning. Terminal vertical motion uses the scan order at this
boundary when counting the rows crossed.
Native bidirectional wrapping measures fallback glyphs against the exact
text-area width and breaks the visual glyph stream. Redisplay, motion,
and position queries use the same rows, including line prefixes, wrap
prefixes, and word boundaries. A row can span separate parts of the
buffer, so AppKit keeps each glyph's source position for pointer events
and anchors `window-start` to the visual row containing it. A newline can
occupy the trailing fringe when the row fills the text area.
An automatic composition contributes one glyph to bidirectional wrapping
and retains all of its source positions for the caret and pointer queries.
Its measured glyph replaces any overlapping shaping run in the row plan.
Empty display rows following a right-to-left paragraph use its direction
for line prefixes. Pixel-size queries include the line prefix at a range
endpoint at the start of a logical line, including in an empty buffer.
For character wrapping, they measure the continuation prefix at the
source position where the next row begins. They use the window body
width to locate the start of the requested range.
In word-wrapped text, measurement looks past the range endpoint to find
the next break opportunity. When category wrapping is enabled, the
measured buffer's category table supplies the break permissions.
`word-wrap-by-category` defaults to nil.
For native left-to-right rows of ordinary text, redisplay measures the
word and its trailing spaces before selecting a break. Continuation
prefixes from text properties and window-specific overlays follow each
row's source position. Box borders contribute to glyph hit geometry.
Native `vertical-motion` converts fractional columns to pixels and uses the
paragraph's leading edge for forward motion and explicit column targets.
It uses redisplay's automatic composition widths and resolves the source
position according to the direction of the shaped run. Backward motion
replays the character scan limit when several displayed rows share a
logical line.
Scroll commands traverse these visual rows and use the glyph's pixel offset
when preserving point's screen position.
Before native redisplay, a cursor line clipped at the top is restored
when it fits and `make-cursor-line-fully-visible` allows it. Rows taller
than the text area retain their pixel scroll offset.
On the next native redisplay, a forced `set-window-start` clears the pixel
scroll offset unless `set-window-vscroll` asked to preserve it.
The forced start moves point into the viewport when needed and runs
`window-scroll-functions`. With `NOFORCE`, redisplay keeps point and runs
the scroll functions if it has to choose a different start.
AppKit window titles use the explicit `title`, then the explicit `name`,
then `frame-title-format`. The native edited indicator follows the selected
file buffer's modification state. An explicit title or name keeps the
existing proxy file across buffer changes.
GNU's `command-line-1` then processes the live
argument list before the final startup hooks run. The PTY smoke test reads
from the minibuffer during init and continues editing in that terminal.

Startup: `term/ns-win`, `term/common-win` and `fontset` are
pre-registered features, so `(require ...)` would skip them — they
are loaded explicitly with `load_library` in `Interp::new` after the
other dumped libraries (need `cl-generic` first for ns-win's
`cl-defmethod`). This makes the Lisp-layer functions real at -Q:
`ns-handle-nxopen`, `ns-parse-geometry` (Nextstep order
`top left height width`), `x-handle-*`, `x-compose/decompose-font-name`,
`ns-*-working-text`, `ns-define-service`, `x-file-dialog`,
`x-begin-drag` (which consults the `XdndSelection` local binding and
signals `No local value for XdndSelection` like GNU). Full
`mapatoms` diff vs the NS reference build: 128/128 `ns-*`/`x-*`
names bound — GNU marks many as `subr` only because that build has
nativecomp (functions compile to native subrs).

Regression suite: `tests/nsgui.rs` (macOS-gated, 4 tests).

## WebKit xwidgets on macOS

The macOS GUI installs the `xwidget-internal` feature and loads the bundled
`xwidget.el` through the normal Lisp loader. The interpreter owns the
models, view identities, and pending JavaScript callbacks. The main thread
owns all Cocoa objects in `crates/gui/src/xwidget.rs`. Requests and events
contain IDs and ordinary Rust data, so neither Lisp values nor AppKit
objects cross the thread boundary.

Redisplay uses inline display-glyph geometry to position and clip a native
`WKWebView` to a text window. A browser glyph can replace the invisible URL
character that anchors it. The visible view publishes six clipping and
position values to Lisp, and `xwidget-event` in `special-event-map` delivers
navigation, download, and JavaScript events. `WKFindConfiguration` handles
incremental search. Lisp key events are sent to the web view as AppKit key
events. New window targets navigate in the current view, and attachment
responses are handed to the bundled Lisp download callback to prompt for a
destination. WebKit opens an AppKit sheet for HTML file uploads and receives
the selected URLs on confirmation. The committed main document's HTTP CSP
sandbox controls Lisp-initiated JavaScript. When the policy blocks scripts,
the Lisp API reports it synchronously and drops the pending callback.
Retiring a model releases its native view and pending callbacks. Portable
images reject model and view handles.

The ignored `macos_window_hosts_webkit_xwidget_and_dispatches_javascript`
test opens a local Japanese HTML fixture in the native view, verifies layout
and a structured JavaScript result, then kills the model. The ignored
`macos_window_exercises_webkit_search_keys_popup_and_download` test uses a
loopback server to check search selection, Japanese input, redirected popup
navigation, CSP sandbox handling, and the saved download. Run both under
the external guard for tests that open native windows.

## Native compilation (`crates/runtime/src/lisp/builtins/comp.rs`)

Not a libgccjit port — an equivalent pipeline: parse `.el`, generate
C, compile with system `cc` into a shared object named `*.eln`, and
`dlopen` it. `(native-comp-available-p)` is t iff `cc` is usable.
The backend feature is `native-compile`; do not also provide `native-comp`.
Feature presence describes the included backend while the availability
predicate probes the runtime compiler. Optional `dbusbind`/`lcms2`
features remain gated by successful runtime library loading.
Regressions: `qa_feature_capabilities` and `tests/nativecomp.rs`.

Architecture:

- Generated C treats Lisp values as opaque `em_obj` handles; every
  operation goes through an `em_api` callback table (cons/car/cdr,
  intern, funcall, eval, set, signal, …). `em_env` is the `Interp`
  pointer while loading/calling.
- `EmObj` handles index a thread-local object table (`Value` holds
  `Rc`, so all native-comp state — `OBJTAB`, `NATIVES`,
  `UNITS`, `PENDING` — is `thread_local!`, never `static Mutex`).
- Native functions register as `Subr`s via `api_defsubr`.
  `Subr::invoke` looks up their C entry and metadata by function object
  identity. The registry grows as units load and is shared by cooperating
  Lisp stacks on the same OS thread.
- Resolving serialized native constants preserves a pending Lisp quit.
  The first lookup can decode a literal before caching it, so it uses
  a reader entry point with the same quit behavior as later cache hits.
  `qa_native_bindings` covers the pending quit after a cold native call.
- `defmacro` forms are serialized in the unit and evaluated at load
  time (so they stay macros, `macrop` → t); unsupported bodies
  (unwind forms, closures) fall back to interpreter eval via
  `make-interpreted-closure`.
- File units retain the macroexpanded top-level program, interleaving
  ordinary forms with native function registration in source order.
  Ordinary initialization runs on every load, not during compilation;
  `eval-when-compile` and `eval-and-compile` retain their phase semantics.
  A failed load keeps earlier definitions callable and skips later forms.
  Existing `.eln` files must be recompiled to gain corrected generated
  code or newly retained top-level forms; old units remain loadable.
- File compilation propagates reader errors, including malformed tails after
  valid definitions. Only clean EOF ends the source scan; failure restores
  compiler-local macros and bindings without creating or replacing output.
- The system C driver receives `native-comp-speed` as an optimization level,
  `native-comp-debug` as debug flags, and the compiler and driver option lists
  as individual arguments. Debug level 2 and above leave generated C next to
  the `.eln`. Safe file-local speed and debug settings are collected in the
  same temporary source buffer that determines lexical binding.
- Files marked `no-native-compile` or `no-byte-compile` skip `.eln` output.
  At file speed -1, GNU's byte compiler builds the bytecode stream embedded
  in a shared `.eln`. A `speed` declaration can select bytecode for a single
  definition, or opt it back into native code in a bytecode file. Unit code
  evaluates embedded bytecode using the compiled reader and the enclosing
  native load's history and hooks. The V3 cache keeps these units away from
  older runtimes, and the loader still accepts both older entry points.
- Native `and` starts with the identity `t`, so `(and)` returns `t`;
  nonempty `and` and `or` retain left-to-right short-circuit evaluation.
- Native literal objects (including quote and fallback body constants) are
  read once per registered function and retained as Values, never temporary
  object-table handles. Nested native calls restore the caller's constant
  cache. Runtime allocation and ordinary file initialization remain fresh.
  Existing `.eln` files remain loadable but need recompilation for this fix.
- Direct native string constants retain their source byte-kind flags as well
  as their raw characters, including unibyte bytes and explicitly multibyte
  ASCII. The constant cache distinguishes identical bytes of different kinds.
  The kind-aware callback is appended to preserve existing unit ABI; old
  `.eln` files remain loadable and need recompilation for this correction.
- `.eln` naming matches GNU: `<base>-<md5(truename)[:8]>-<md5(contents)[:8]>.eln`
  under the versioned user cache. At startup `native-comp-eln-load-path`
  contains the user's `eln-cache/`, the nonempty entries of
  `EMACSNATIVELOADPATH` in reverse order, and the installation's
  `native-lisp/` directory. GNU startup.el handles cache redirection from
  early-init.el and changes to the init directory. `comp-el-to-eln-filename`
  uses an explicit target or the first writable or creatable configured
  directory. Compilation and filename queries use the same
  `comp-native-version-dir` and the `preloaded/` subdirectory for files
  selected by `comp-file-preloaded-p` or `LISP_PRELOADED`.
  The cache version includes the target triple. On macOS the compiler probe
  checks the predefined CPU macro with the requested `-arch`, including
  when an Intel slice runs under Rosetta. Rosetta sessions launch the
  system Apple driver as arm64 and pass `-arch x86_64` for generated code.
  Compiler selection uses the existing PATH order and invokes an explicit
  `REMACS_CC` directly. If the arm64 driver fails its probe, the launcher
  tries the driver through its normal invocation. A successful link publishes its
  output by renaming it into place. Standalone function compilation uses
  unique files under `temporary-file-directory`.
- When a library resolves to byte-code, the loader searches the native
  cache for the matching source digest and requires the unit to be at
  least as new as the byte-code. An explicit `.elc` name and
  `load-no-native` select byte-code. Cached native loads record the
  effective `.elc` in `load-history` and expose the actual unit through
  `load-true-file-name`. A compressed source uses the decompressed digest
  of its first stream. Installed Lisp cache keys survive application moves.
- Interactive bytecode loads record eligible `defalias` definitions for
  `native-comp-jit-compilation`. The next timer check passes the source to
  `comp-run` for late loading. The snapshot precedes after-load hooks, so
  replacing a function there protects it from the late initializer. Load
  overrides, disabled JIT and batch execution skip automatic scheduling.
  Missing sources and compiler exclusions follow the existing load and
  scheduling policies. A temporary sibling
  link lets the native loader open a replaced unit at a distinct path
  while retaining its directory for relative dependencies.
- `native-compile` accepts files, symbols, and lambda objects;
  `native-compile-directory` uses the GNU recursive synchronous driver.
  `native-compile-async` uses GNU's `comp-run` job queue, selectors and
  sentinels. Each worker starts a separate batch REmacs with
  `-no-comp-spawn` and calls the C emitter. Late loading invokes a
  separate unit initializer that only replaces definitions matching
  `comp-deferred-pending-h`. The normal load `(load "x.eln")`
  works — `load.rs` prefers `.eln` over `.elc`/`.el` like GNU and
  routes through `comp::native_load_file`. `--batch -f
  batch-native-compile FILE...` works via `command-line-args-left`
  (main.rs now implements `-f`/`--funcall`, which GNU had and remacs
  lacked).
- `native-elisp-load` returns the last native function registered by
  ordinary initialization. Files compiled wholly as bytecode at
  `native-comp-speed` -1 carry their compilation unit as the result.
  Other initializer-only and late loads return nil.
  `subr-native-comp-unit` exposes the unit for an individual native
  function's filename and metadata.
- The bundled Lisp batch commands handle the command line and output
  directories. With `NATIVE_DISABLED=1`, `batch-byte+native-compile`
  calls `batch-byte-compile`. Otherwise one compiler frontend produces
  both artifacts. The native unit registers C entries backed by the spilled
  bytecode, and the batch driver writes the companion `.elc` from the same
  compilation. Definitions declared at speed -1 remain bytecode in both
  artifacts. `tests/nativecomp.rs` exercises the batch command and loads
  both results.
- Public `native-compile` and `native-compile-async` are Lisp wrappers
  installed at startup in `Interp::new`. `interactive-form`,
  `commandp`, `call-interactively`, `documentation`, and
  `subr-native-lambda-list` consult the native metadata table.
  Native file compilation retains the command's mode list for
  `command-modes` and mode-aware completion. `qa_command_modes` covers
  interpreted commands, bytecode, native files and completion filtering.
- The bundled compiler libraries use bytecode generated by
  `tools/gen_boot_elc.py` on demand. The loader keeps the active C compiler
  entry points across top-level forms and after-load callbacks from shipped
  comp and comp-run. Explicit source loads, edited installed sources, and
  user load-path copies retain their source behavior. `qa_native_comp_load`
  covers compilation from an after-load callback, explicit reloads,
  comp-run initialization and a user comp.el override.
- With `comp-dry-run` enabled, `native-compile` calls the preserved Lisp
  driver. The compiler reads primitive arities from the startup table and
  runs its LAP and LIMPLE passes with the configured hooks. The final pass
  skips code emission. `qa_native_dry_run` covers files and functions.
- Native compilation with `comp-post-pass-hooks` or `comp-disabled-passes`
  uses the Lisp driver's pass sequence and its compilation context.
  The final backend consumes that context in the current process or the
  compiler child. It emits C from final LIMPLE blocks with scalar
  constants, slot assignments, branches on nil, and primitive calls.
  Dynamically scoped functions bind required, optional, and rest
  parameters and restore them after returning or signaling.
  Functions with unsupported instructions use the spilled bytecode.
  Standalone functions with a captured lexical environment also use this
  frontend, so a free reference reads its captured slot. The regression
  `compiling_an_instantiated_closure_keeps_its_lexical_value` exercises the
  compiler worker and calls the loaded function.
  A separate initializer handles late-load definitions.
  Registration checks the pending definition against the current function cell
  and leaves the pending entry available if a function setter signals.
  Standalone compilation returns the callable function
  registered by its unit. The file and function pass-hook tests in
  `tests/nativecomp.rs` cover both compiler processes and execute the
  resulting functions.
- The direct C compiler dynamically binds `comp-native-compiling` while
  expanding and compiling Lisp. The binding unwinds on success and on
  compile-time errors. `qa_native_compile_phase` covers both compile-time
  forms and subsequent loading of the native file.
- Dynamic let/let* bindings and dynamic-function parameters use the real
  specbind stack through the native API. Evaluate parallel initializers before
  binding, unwind native scopes normally, and restore partially installed
  bindings after failed callbacks. Lexical-function arguments stay lexical
  even when their names are special; compiled inner dynamic lets shadow those
  arguments as GNU native code does. Use the real byte-optimize-letX rules,
  normalizing bare binders to one-element lists as cconv does before calling
  the optimizer. Honor byte-optimize and propagate compile-time callback exits.
  qa_native_letstar covers 37 GNU checks, including omitted initializers.
- Native value reads call the C getter without an extra funcall unless a
  symbol-value trampoline has been installed. Replacing/restoring that subr
  retains GNU's trampoline behavior; the enable variable and portable images
  preserve its state. New file units export remacs_eln_init_v4 and use the v4 cache.
  The loader accepts older initialization entry points and API prefixes. qa_native_bindings
  covers 33 GNU checks; nativecomp tests load a real old-prefix C unit.
- `comp-libgccjit-version` → nil (no jit), same as a GNU
  `--without-native-compilation` build's surface.
- `comp--*` internals cover the stable entry points only
  (`comp--register-subr`, `comp--init/release-ctxt`,
  `comp--compile-ctxt-to-file0`, `comp--late-register-subr`,
  `comp--install-trampoline`).

Regression suite: `tests/nativecomp.rs` and the `qa_native_*` fixtures.

## Subprocess environments (`crates/runtime/src/lisp/process/environment.rs`)

Subprocess environments are built by `crates/runtime/src/lisp/process/environment.rs`
from the current Lisp `process-environment` binding. Async children,
`call-process`, `call-process-region`, `process-lines` and shell command
helpers clear inherited OS variables and install this child-local copy;
they never mutate the editor's OS environment. Like GNU, the first entry
wins (bare names suppress later assignments), only the initial string
prefix of the list is consumed, and entries end at the first NUL.
Unibyte values retain their bytes. Program lookup uses Lisp `exec-path`
before applying the child's PATH. Regression: `qa_process_environment`.

`shell-file-name` initially uses the startup `SHELL` value, including an
empty string, and defaults to `/bin/sh` only when unset. `ESHELL` does not
override this default; later `setenv` calls do not reset it. Explicit Lisp
bindings still select the execution shell. The Rust `shell-command` and
`shell-command-to-string` use those bindings and `shell-command-switch`,
with the normal exec-path and process-directory resolution.
Regression: `shell_environment`
uses independent processes with GNU checks and both ELC modes (#295).

`editor::process_directory` validates the launching buffer's
`default-directory`, using `unhandled-file-name-directory` (nil means
HOME), and sets each child's `Command::current_dir` without changing the
editor's OS directory. Relative program/exec-path names and synchronous
input files resolve against this directory. Existing PWD entries are
corrected to the logical child directory, including symlinks; an unset
PWD stays unset. Invalid directories signal `Setting current directory`
with the original Lisp name. Regression: `qa_process_directory`.

Executable lookup preserves `exec-path` element order, including nil
entries for the child directory and dotted list prefixes. A nil path
uses that directory; a nonempty path has no implicit cwd fallback.
Relative program names containing slashes still search each entry.
`faccessat(..., X_OK, AT_EACCESS)` checks effective execution permission;
later missing candidates preserve earlier specific errors (permission,
directory, symlink loop). Regression: `qa_process_exec_path`.

## Minibuffer reads (`crates/runtime/src/lisp/eval.rs` + `crates/runtime/src/editor/mod.rs` + `src/term`)

`read-file-name` delegates to `read-file-name-function`, with
`read-file-name-default` as its fallback. `completing-read` passes all eight
arguments to `completing-read-function` before input and validation. A nil
function signals `void-function`. Empty completion with nil DEF keeps the
empty string. A non-nil list DEF selects its car, including nil or non-string
cars. `read-buffer` converts a buffer default to its name and binds
`completion-ignore-case` before dispatching. A custom `read-buffer-function`
receives the original prompt and gets a fourth argument when a predicate
was supplied. The default reader passes that predicate to `completing-read`.
`completing-read-multiple` remains the real `crm.el` autoload so separator
regexps, prompt formats, properties and per-element completion share GNU's
implementation. Completion style overrides use the dynamic `let` expansion
of `cl-progv` when the boot libraries load from source. Regressions:
`qa_crm`, completion cases in `batch_input`,
and `tui_multiple_completion_completes_each_element`.
`f_completing_read_default` does
`completing-read-default`'s work in Rust: picks
`minibuffer-local-must-match-map`/`minibuffer-local-completion-map` by
REQUIRE-MATCH, composes `minibuffer-local-filename-completion-map` on
top while `minibuffer-completing-file-name' is non-nil (so its nil SPC
binding un-binds `minibuffer-complete-word`), specbinds
`minibuffer-completion-table'/`-predicate'/`-confirm'/`--require-match',
then `minibuf_read`. The default readers validate initial contents before
reading stdin or opening a minibuffer. A cons must contain a string in its
car and nil or a fixnum in its cdr. Completion translates its zero-based
position to the minibuffer's one-based position.
`minibuf_read` is `read_minibuf`: installs the
prompt (field props), KEYMAP or `minibuffer-local-map' as the buffer's
`local-keymap', runs `minibuffer-setup-hook' (plain, not safe), pushes
the `exit' catch tag, and the front-end `minibuf_loop' dispatches keys
through the minibuffer's real keymaps until `exit-minibuffer's throw
(`minibuf_exited') or `minibuffer-quit-recursive-edit'
(`minibuf_exit_fn' — called after unwinding).  `execute-extended-command'
goes through Lisp `read-extended-command' (must-match completion).

Gotchas: `subr_interactive`'s sentinel for `(interactive)' is
`"\u{1}nil"` — a literal backslash typo in the table silently parses
as 8 unknown letter codes and breaks every affected command with
`wrong-number-of-arguments` on RET (regression: `exit-minibuffer` in
the minibuffer).  `minibuf_loop` must propagate `poll_key` errors —
swallowing them spins forever on dead input.

Regression suite: `tests/tui_session.rs` (scripted `KeyIo` drives
C-x C-f/TAB/C-x b/M-x/C-x C-s/C-g/C-x C-c through the real loop, and
captures `render_grid` output for the point-visibility scroll test).

Physical terminal frames reserve a row for `menu-bar-lines` when enabled.
The top-level labels come from the current buffer's active maps and menu
update hooks. `frame-total-lines` includes the menu row and `frame-height`
reports the text height. Window edges and `menu-bar-menu-at-x-y` use absolute
terminal cells, including the space after each menu label. The local PTY
setup fixture covers painting, coordinates, and toggling the row.
The terminal tab bar occupies the following row. It uses Lisp's tab-bar
keymap to format captions and apply `tab-bar-auto-width`. The terminal
window tree reserves both bars, while frame total lines follow the device.
Terminal popups share the menu entry and selection model with graphical
popups. Terminal input goes through the keyboard translation maps before
`tty-menu-navigation-map`. A top-level menu switch returns frame-relative
coordinates to Lisp `popup-menu`, which opens the adjacent menu.

Echo-area messages resize the live terminal minibuffer and window tree.
Fractional height limits use the terminal rows inside the frame bars.
`grow-only` retains extra rows until the message is cleared. `inhibit-message`
keeps the visible message and still records new messages in `*Messages*`.

`term::render_grid` keeps point visible by updating `window-start`
and `window-hscroll`. Vertical redisplay honors the configured margins,
scroll step, conservative scrolling and aggressive scrolling. The default
recenters point once it crosses the window edge. `vertical-motion` uses
the displayed line breaks and the visible start of the target line. A
column specified in the movement pair offsets that target. Visual line
commands use the frame's character width to preserve the cursor column.
Line numbers reserve two padding columns. Redisplay, wrapping and position
queries share that gutter width. `posn-at-point` returns text-area coordinates
and `line-number-display-width` includes the padding in pixelwise values.
With bidirectional redisplay enabled, a wide glyph whose first cell fits
before the continuation marker contributes to `window-end`. Logical motion
still starts the next display row at that glyph. Horizontally truncated
terminal rows report their full buffer extent through `window-end`.

Scrolling primitives live in `crates/runtime/src/editor/mod.rs` (`window_scroll'):
like GNU's `window_scroll' they move the window's `start' AND, when
the scroll would leave point outside the window, move point to the
edge GNU picks — first visible line on scroll-up, last on scroll-down
— so render_grid's snap-back cannot cancel the scroll.  C-v/M-v are
the Lisp `scroll-*-command's in `lisp/window.el' (loaded via
EMBEDDED_LISP), which call the `scroll-up'/`scroll-down' subrs;
defaults are `text_rows - next-screen-context-lines' and raw `P'
prefixes like `(4)' are decoded via `scroll_arg'.  `select-window'
saves the previously selected window's buffer point into
`window-point' (only when that window shows the current buffer —
`with-selected-window'/`scroll-other-window' depend on it).
Horizontal scrolling follows GNU's `suspend_auto_hscroll' model:
`scroll-left'/`scroll-right'/`set-window-hscroll' set
`Window.suspend_hscroll' (plus `min_hscroll' when given the
interactive SET-MINIMUM arg) instead of moving point, and
`render_grid' skips its cursor-column hscroll snap while suspended —
clearing it as soon as point differs from the edit-tracking old-point marker (the
old_pointm check in GNU xdisp.c) and clamping the displayed cursor
to the window edge meanwhile.  `auto-hscroll-mode' is read
buffer-locally per window (t default).  `scroll-left'/`-right' are
`disabled' commands under GNU — `C-x <'/`C-x >' prompt first.
Regression: `tui_hscroll_suspends_until_point_moves' in
tests/tui_session.rs.
The default automatic horizontal scroll centers the point at end of buffer.
An explicit newline uses GNU's right margin for the cursor.

The face at an accessible newline supplies the `:extend` background for
the empty cells at the end of its row.

Faces: `render_grid' also emits `Grid.attrs[y][x]` (a `CellStyle' per
cell — fg/bg RGB, bold/italic/underline/overline/strike/inverse/
extend).  `style_at_pos' merges GNU's `compute_char_face' order:
`default' seeds, the active `region' face, `face'/'font-lock-face'
text props (later runs win), then overlays sorted by ascending
`priority' (a `window' property restricts an overlay to its window;
nil = all).  `FaceCtx::named' merges `face_t_table' (new-frame
defaults) under `face_table' (defface/spec layer) over
`builtin_face_defaults' — the `(t ...)'/`((type tty) (class mono)
...)' fallbacks of GNU's defface specs for faces whose files aren't
booted (`isearch'→inverse, `lazy-highlight'→underline, `region'→
gray bg + extend, `highlight'/`match'→inverse, mode-line faces→
inverse/bold).  Colors come from `#rgb`/`#rrggbb` or
`color-name-rgb-alist' + the eight tty-standard names;
`:distant-foreground' fills fg only when no real :foreground (GNU
drops it when it blends in); `:inherit' chains through
`face-resolve' (face-alias aware).  The crossterm front-end emits
true-color SGR escapes (fg default → SGR 39); gpui maps styles to
highlights incl. a `defhighlight' cache for font-lock runs.
`isearch_loop' itself installs real overlays after each key —
`isearch' face + priority 1001 on the current match,
`lazy-highlight' + priority 1000 + `window' on other visible matches
(isearch.el isn't booted, so the step logic lives in Rust;
`search-highlight'/`isearch-lazy-highlight' gate it, unbound→t).
Regression: `isearch_extends_match_in_place_and_overlays_paint',
`tui_isearch_highlights_matches', `tui_face_text_props_and_region_paint'.

The GPUI view registers `EntityInputHandler` on its full-size canvas during
paint. Plain characters arrive through OS text commits; only modifier and
named command keys use `on_key_down`, preventing duplicate ASCII insertion.
`GuiEvent::Text` forwards every Unicode scalar in order through `ChanIo` and
the shared command loop, including supplementary and combining characters.
The input client owns only provisional composition text, with UTF-16 ranges
normalized at scalar boundaries; marked text is previewed and committed once.
Candidate bounds follow the grid cursor. `gui::` tests cover registration,
commands, composition ranges and a UTF-8 file saved through the logic thread
(#292).

To exercise the system Japanese IME, send virtual key codes to the test
process with `CGEventPostToPid` while its editor is the key window.
A synthetic `NSEvent` carrying a prefilled string can bypass composition
even in an AppKit `NSTextView`. With Japanese Romaji input selected, typing
`nihonn`, Space and Return produced `日本` in both controls. Restore the
input context's original source when the test finishes.

Native menus and keyboard input use the map selected by `use-global-map`.
The Lisp variable `global-map` holds the default map. Menu fixtures that
replace the default select it with `(use-global-map global-map)`.

GPUI pointer events use logical pixels. Build test coordinates with the
view's cell width and line height, since the frame geometry reports backing
pixels on Retina displays. Mouse-motion notifications coalesce until the
receiver reads the latest position. A zero-duration input poll must still
consume events already in the channel.


