//! Incremental search state, overlays, and nested input loop.
use super::*;

/// Incremental search loop (C-s / C-r). Reads keys directly until the
/// search exits via RET, C-g, or a non-search key (which is then
/// re-dispatched as a command, like Emacs).
///
/// `point` semantics follow Emacs: forward searches leave point after
/// the match, backward searches leave it at the match start. C-g
/// restores the entry position; RET exits and sets the mark there.
/// Live state of an incremental search.
pub(super) struct Isearch {
    pub(super) query: String,
    /// History of match positions; last is the current match.
    pub(super) positions: Vec<usize>,
    /// Match spans (beg, end) parallel to `positions`.
    pub(super) spans: Vec<(usize, usize)>,
    /// Last successful regexp match-data, including group 0, 0-based.
    match_groups: Vec<Option<(usize, usize)>>,
    pub(super) failing: bool,
    wrapped: bool,
    /// Character index in QUERY where the currently failing suffix begins.
    pub(super) fail_pos: Option<usize>,
    /// Current value of `isearch-case-fold-search'.
    pub(super) case_fold: Value,
    /// Current value of `isearch-invisible'.
    invisible: Value,
    /// Snapshots of query/match state, one per reversible key operation.
    history: Vec<IsearchHistory>,
    pub(super) start: usize,
    /// Search boundary, reset to the current match when direction changes.
    search_origin: usize,
    pub(super) backward: bool,
    pub(super) regexp: bool,
    regexp_function: Value,
    word_search: bool,
    char_fold: bool,
    symbol_search: bool,
    lax_whitespace: bool,
    regexp_lax_whitespace: bool,
    quote_next: Option<i128>,
    yank_until_char: bool,
    /// Whether the previous isearch command yanked from the kill ring.
    kill_yank_active: bool,
    prefix_argument: Option<SearchPrefix>,
    keymap_prefix: Vec<i128>,
    /// The `isearch' overlay on the current match (handle or None).
    pub(super) match_ov: Option<Value>,
    /// `lazy-highlight' overlays on the other visible matches.
    pub(super) lazy_ovs: Vec<Value>,
    /// Pending visible-match scan, advanced by the isearch loop so the
    /// configured initial delay and interval do not block input handling.
    lazy_scan: Option<LazyHighlightScan>,
    /// Per-capture overlays on the current regexp match.
    submatch_ovs: Vec<Value>,
    lazy_count_current: Option<usize>,
    lazy_count_total: Option<usize>,
    lazy_count_invisible: Option<usize>,
    lazy_count_prefix: String,
    lazy_count_suffix: String,
}

struct LazyHighlightScan {
    position: usize,
    window_end: usize,
    current_span: (usize, usize),
    window: Value,
    next_at: std::time::Instant,
    interval: std::time::Duration,
    max_at_a_time: usize,
}

#[derive(Clone, Copy)]
enum SearchPrefix {
    Universal(i128),
    Number(i128),
    Minus,
}

impl SearchPrefix {
    fn number(self) -> i128 {
        match self {
            Self::Universal(number) | Self::Number(number) => number,
            Self::Minus => -1,
        }
    }

    fn value(self, i: &mut Interp) -> Value {
        match self {
            Self::Universal(number) => Value::list(vec![Value::integer(number)]),
            Self::Number(number) => Value::integer(number),
            Self::Minus => Value::Sym(i.q("-")),
        }
    }
}

fn isearch_delay_seconds(i: &mut Interp, name: &str, default: f64) -> f64 {
    let Some(symbol) = i.q_soft(name).filter(|symbol| i.bound_p(*symbol)) else {
        return default;
    };
    match i.symbol_value(symbol) {
        Value::Int(seconds) => (seconds as f64).max(0.0),
        Value::Float(seconds) if (*seconds).is_finite() => (*seconds).max(0.0),
        _ => default,
    }
}

fn isearch_delay_duration(seconds: f64) -> std::time::Duration {
    std::time::Duration::try_from_secs_f64(seconds)
        .unwrap_or_else(|_| std::time::Duration::from_secs(365 * 24 * 60 * 60))
}

fn dispatch_isearch_mouse<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    input: InputEvent,
) -> io::Result<()> {
    let depth = i.specbind_depth();
    let overriding = i.q("overriding-terminal-local-map");
    let saved_map = i.q("isearch--saved-local-map");
    let isearch_map_symbol = i.q("isearch-mode-map");
    let previous_map = i.symbol_value(overriding);
    let isearch_map = i.symbol_value(isearch_map_symbol);
    if let Err(flow) = i
        .specbind(saved_map, previous_map)
        .and_then(|()| i.specbind(overriding, isearch_map))
    {
        if let Err(cleanup) = i.unbind_to(depth) {
            report_flow(i, cleanup);
        }
        report_flow(i, flow);
        return Ok(());
    }

    let mut keys = Vec::new();
    let mut arg_mode = false;
    let result = match input {
        InputEvent::MouseDown(mouse) => dispatch_mouse_down(i, mouse, &mut keys, &mut arg_mode),
        InputEvent::Mouse(mouse) => dispatch_mouse(term, i, mouse, &mut keys, &mut arg_mode),
        InputEvent::TouchEnd {
            modifiers,
            position,
        } => dispatch_touch_end(term, i, modifiers, position, &mut keys, &mut arg_mode),
        _ => Ok(()),
    };
    if let Err(flow) = i.unbind_to(depth) {
        report_flow(i, flow);
    }
    result
}

struct IsearchHistory {
    query: SavedSearchQuery,
    positions_len: usize,
    spans_len: usize,
    match_groups: Vec<Option<(usize, usize)>>,
    failing: bool,
    wrapped: bool,
    fail_pos: Option<usize>,
    case_fold: Value,
    regexp: bool,
    regexp_function: Value,
    word_search: bool,
    char_fold: bool,
    symbol_search: bool,
    lax_whitespace: bool,
    regexp_lax_whitespace: bool,
    invisible: Value,
    backward: bool,
    search_origin: usize,
    kill_yank_active: bool,
}

enum SavedSearchQuery {
    Length(usize),
    Text(String),
}

/// Run one search; returns the point, match span, and 0-based spans for
/// the full match and each capture group, or None when it doesn't match.
fn isearch_search_pattern(
    i: &mut Interp,
    query: &str,
    regexp: bool,
    word_search: bool,
    char_fold: bool,
    symbol_search: bool,
    regexp_function: &Value,
    regexp_function_lax: bool,
) -> Option<(String, bool)> {
    let (pattern, regexp) = if char_fold {
        let function = Value::Sym(i.q("char-fold-to-regexp"));
        match i.apply(&function, vec![Value::string(query)]) {
            Ok(Value::Str(pattern)) => (pattern.borrow().to_unicode_lossy(), true),
            _ => return None,
        }
    } else if symbol_search {
        (
            crate::buffer::primitives::symbol_search_regexp(i, query, false).to_unicode_lossy(),
            true,
        )
    } else if word_search {
        (
            crate::buffer::primitives::word_search_regexp(i, query, false).to_unicode_lossy(),
            true,
        )
    } else if !regexp_function.is_nil() {
        let function = regexp_function.clone();
        match i.apply(
            &function,
            vec![Value::string(query), Value::from_bool(regexp_function_lax)],
        ) {
            Ok(Value::Str(pattern)) => (pattern.borrow().to_unicode_lossy(), true),
            _ => return None,
        }
    } else {
        (query.to_owned(), regexp)
    };
    Some((pattern, regexp))
}

fn search_spaces(i: &Interp, enabled: bool) -> Value {
    if enabled {
        i.q_soft("search-whitespace-regexp").map_or(Value::Nil, |id| i.symbol_value(id))
    } else {
        Value::Nil
    }
}

fn isearch_search(
    i: &mut Interp,
    query: &str,
    backward: bool,
    regexp: bool,
    word_search: bool,
    char_fold: bool,
    symbol_search: bool,
    regexp_function: &Value,
    regexp_function_lax: bool,
    lax_whitespace: bool,
    from: usize,
    case_fold_search: bool,
    allow_invisible: bool,
) -> Option<(usize, usize, usize, Vec<Option<(usize, usize)>>)> {
    if query.is_empty() {
        return Some((from, from, from, vec![Some((from, from))]));
    }
    let (mut pattern, mut regexp) = isearch_search_pattern(
        i,
        query,
        regexp,
        word_search,
        char_fold,
        symbol_search,
        regexp_function,
        regexp_function_lax,
    )?;
    let spaces = search_spaces(i, lax_whitespace && pattern.contains(' '));
    if !regexp && matches!(&spaces, Value::Str(_)) {
        let quote = Value::Sym(i.q("regexp-quote"));
        let Value::Str(quoted) = i.apply(&quote, vec![Value::string(pattern)]).ok()? else {
            return None;
        };
        pattern = quoted.borrow().to_unicode_lossy();
        regexp = true;
    }
    let spaces_var = i.q("search-spaces-regexp");
    let mut esc = String::new();
    for c in pattern.chars() {
        if c == '\\' || c == '"' {
            esc.push('\\');
        }
        esc.push(c);
    }
    let fn_name = match (backward, regexp) {
        (false, false) => "search-forward",
        (true, false) => "search-backward",
        (false, true) => "re-search-forward",
        (true, true) => "re-search-backward",
    };
    // +1 for the point→char offset used by these primitives.
    let mut search_from = from;
    let mut skipped_invisible = false;
    loop {
        let src = format!(
            "(let ((case-fold-search {})) \
               (progn (goto-char (min {} (point-max))) \
               (and ({} \"{}\" nil t) \
                    (list (1- (point)) (1- (match-beginning 0)) (1- (match-end 0)) \
                          (match-data t)))))",
            if case_fold_search { "t" } else { "nil" },
            search_from + 1,
            fn_name,
            esc
        );
        let mark = i.specbind_depth();
        i.specbind(spaces_var, spaces.clone()).ok()?;
        let matched = i.eval_str(&src);
        i.unbind_to(mark).ok()?;
        let hit = match matched {
            Ok(v) => v.list_to_vec().ok().and_then(|items| {
                let position = items.first()?.int()? as usize;
                let beg = items.get(1)?.int()? as usize;
                let end = items.get(2)?.int()? as usize;
                let data = items.get(3)?.list_to_vec().ok()?;
                let groups = data
                    .chunks_exact(2)
                    .map(|pair| match (pair[0].int(), pair[1].int()) {
                        (Some(beg), Some(end)) => Some((
                            (beg as usize).saturating_sub(1),
                            (end as usize).saturating_sub(1),
                        )),
                        _ => None,
                    })
                    .collect();
                Some((position, beg, end, groups))
            }),
            _ => None,
        };
        let Some(hit @ (_, beg, end, _)) = hit else {
            if skipped_invisible && let Some(buffer) = i.current_buffer_ref() {
                buffer.borrow_mut().set_point(from);
            }
            return None;
        };
        if allow_invisible || !isearch_span_invisible(i, beg, end) {
            return Some(hit);
        }
        skipped_invisible = true;
        let next = if backward {
            if beg == end {
                beg.saturating_sub(1)
            } else {
                beg
            }
        } else if beg == end {
            end.saturating_add(1)
        } else {
            end
        };
        if next == search_from {
            if let Some(buffer) = i.current_buffer_ref() {
                buffer.borrow_mut().set_point(from);
            }
            return None;
        }
        search_from = next;
    }
}

fn isearch_span_invisible(i: &mut Interp, beg: usize, end: usize) -> bool {
    let invisible_p = Value::Sym(i.q("invisible-p"));
    (beg..end).any(|position| {
        i.apply(&invisible_p, vec![Value::Int(position as i128 + 1)])
            .is_ok_and(|value| value.truthy())
    })
}

fn after_empty_match(i: &Interp, point: usize, backward: bool) -> Option<usize> {
    let buffer = i.current_buffer_ref()?;
    let buffer = buffer.borrow();
    if backward {
        (point > buffer.begv).then(|| point - 1)
    } else {
        (point < buffer.zv).then(|| point + 1)
    }
}

fn isearch_yank_word_or_char(i: &mut Interp, position: usize) -> Option<String> {
    let source = format!(
        "(save-excursion (goto-char (min {} (point-max))) \
           (buffer-substring-no-properties (point) \
             (progn (if (or (eq (char-syntax (or (char-after) 0)) ?w) \
                            (eq (char-syntax (or (char-after (1+ (point))) 0)) ?w)) \
                        (forward-word 1) (forward-char 1)) \
                    (point))))",
        position.saturating_add(1)
    );
    let Value::Str(text) = i.eval_str(&source).ok()? else {
        return None;
    };
    Some(text.borrow().to_unicode_lossy())
}

fn isearch_yank_symbol_or_char(i: &mut Interp, position: usize) -> Option<String> {
    let source = format!(
        "(save-excursion (goto-char (min {} (point-max))) \
           (buffer-substring-no-properties (point) \
             (progn (if (or (eq (char-syntax (or (char-after) 0)) ?w) \
                            (eq (char-syntax (or (char-after) 0)) ?_) \
                            (eq (char-syntax (or (char-after (1+ (point))) 0)) ?w) \
                            (eq (char-syntax (or (char-after (1+ (point))) 0)) ?_)) \
                        (forward-symbol 1) (forward-char 1)) \
                    (point))))",
        position.saturating_add(1)
    );
    let Value::Str(text) = i.eval_str(&source).ok()? else {
        return None;
    };
    Some(text.borrow().to_unicode_lossy())
}

fn isearch_yank_char(i: &mut Interp, position: usize) -> Option<String> {
    let source = format!(
        "(save-excursion (goto-char (min {} (point-max))) \
           (buffer-substring-no-properties (point) \
             (progn (forward-char 1) (point))))",
        position.saturating_add(1)
    );
    let Value::Str(text) = i.eval_str(&source).ok()? else {
        return None;
    };
    Some(text.borrow().to_unicode_lossy())
}

fn isearch_yank_line(i: &mut Interp, position: usize) -> Option<String> {
    let source = format!(
        "(save-excursion (goto-char (min {} (point-max))) \
           (let ((inhibit-field-text-motion t)) \
             (buffer-substring-no-properties (point) \
               (line-end-position (if (eolp) 2 1)))))",
        position.saturating_add(1)
    );
    let Value::Str(text) = i.eval_str(&source).ok()? else {
        return None;
    };
    Some(text.borrow().to_unicode_lossy())
}

fn isearch_yank_until_char(i: &mut Interp, position: usize, delimiter: char) -> Option<String> {
    let source = format!(
        "(save-excursion (goto-char (min {} (point-max))) \
           (let ((start (point)) \
                 (end (search-forward (char-to-string {}) nil t))) \
             (when end (buffer-substring-no-properties start (1- end)))))",
        position.saturating_add(1),
        delimiter as u32
    );
    let Value::Str(text) = i.eval_str(&source).ok()? else {
        return None;
    };
    Some(text.borrow().to_unicode_lossy())
}

fn prepare_isearch_yanked_text(
    i: &mut Interp,
    text: &str,
    case_fold: &Value,
    regexp: bool,
) -> String {
    let mut value = Value::string(text);
    let not_yanks = i
        .q_soft("search-upper-case")
        .map(|symbol| i.symbol_value(symbol))
        .is_some_and(
            |value| matches!(value, Value::Sym(symbol) if i.symbol_name(symbol) == "not-yanks"),
        );
    if case_fold.truthy()
        && not_yanks
        && let Some(downcase) = i.q_soft("downcase")
        && let Ok(downcased) = i.apply(&Value::Sym(downcase), vec![value.clone()])
    {
        value = downcased;
    }
    if regexp
        && let Some(regexp_quote) = i.q_soft("regexp-quote")
        && let Ok(quoted) = i.apply(&Value::Sym(regexp_quote), vec![value.clone()])
    {
        value = quoted;
    }
    match value {
        Value::Str(text) => text.borrow().to_unicode_lossy(),
        other => i.princ_to_string(&other).to_unicode_lossy(),
    }
}

fn isearch_current_kill(i: &mut Interp, rotation: i128) -> Option<String> {
    let current_kill = Value::Sym(i.q("current-kill"));
    match i.apply(&current_kill, vec![Value::Int(rotation)]) {
        Ok(Value::Str(text)) => Some(text.borrow().to_unicode_lossy()),
        Ok(other) => {
            let flow = i.wrong_type_mut("stringp", &other);
            report_flow(i, flow);
            None
        }
        Err(flow) => {
            report_flow(i, flow);
            None
        }
    }
}

fn isearch_quoted_character(key: i128) -> Option<char> {
    let mut code = u32::try_from(key).ok()?;
    if key & CHAR_CTL != 0 {
        code &= !(CHAR_CTL as u32);
        code = match code {
            0x20 => 0,
            0x3f => 0x7f,
            0x40..=0x7e => code & 0x1f,
            _ => code,
        };
    }
    char::from_u32(code)
}

fn isearch_input_method_text(
    i: &mut Interp,
    key: i128,
) -> Result<Option<String>, crate::lisp::error::Flow> {
    let method = i
        .q_soft("current-input-method")
        .filter(|symbol| i.bound_p(*symbol))
        .map(|symbol| i.symbol_value(symbol))
        .unwrap_or(Value::Nil);
    if !method.truthy() {
        return Ok(None);
    }

    // GNU's isearch-x reads through the active input method in a minibuffer.
    // Use a temporary buffer so Quail's composition overlays and region edits
    // cannot touch the buffer being searched. Build the form with symbol IDs:
    // source text would re-intern INPUT-METHOD-FUNCTION after uninterning it.
    let activate_input_method = Value::Sym(i.q("activate-input-method"));
    let with_temp_buffer = Value::Sym(i.q("with-temp-buffer"));
    let funcall = Value::Sym(i.q("funcall"));
    let input_method_function = Value::Sym(i.q("input-method-function"));
    let activate = Value::list(vec![activate_input_method, method]);
    let call = Value::list(vec![funcall, input_method_function, Value::Int(key)]);
    let form = Value::list(vec![with_temp_buffer, activate, call]);
    let result = i.eval(&form)?;
    let events = match result {
        Value::Nil => Vec::new(),
        Value::Int(code) => vec![Value::Int(code)],
        Value::Str(text) => return Ok(Some(text.borrow().to_unicode_lossy())),
        other => other
            .list_to_vec()
            .map_err(|_| i.wrong_type_mut("listp", &other))?,
    };
    let text = events
        .into_iter()
        .filter_map(|event| event.int())
        .filter_map(|code| u32::try_from(code).ok().and_then(char::from_u32))
        .collect();
    Ok(Some(text))
}

fn finish_transient_input_method(i: &mut Interp) {
    let active = i
        .q_soft("current-transient-input-method")
        .is_some_and(|symbol| i.bound_p(symbol) && i.symbol_value(symbol).truthy());
    if active {
        let command = Value::Sym(i.q("deactivate-transient-input-method"));
        if let Err(flow) = i.apply(&command, Vec::new()) {
            report_flow(i, flow);
        }
    }
}

fn edit_isearch_query(
    i: &mut Interp,
    query: &str,
    regexp: bool,
) -> Result<String, crate::lisp::error::Flow> {
    let initial = i.prin1_to_string(&Value::string(query)).to_unicode_lossy();
    let history = if regexp {
        "regexp-search-ring"
    } else {
        "search-ring"
    };
    let source = format!(
        "(let ((map (copy-keymap minibuffer-local-map))) \
           (define-key map \"\\C-s\" 'exit-minibuffer) \
           (define-key map \"\\C-r\" 'exit-minibuffer) \
           (read-from-minibuffer \"I-search edit: \" {} map nil '{}' nil t))",
        initial, history
    );
    match i.eval_str(&source)? {
        Value::Str(text) => Ok(text.borrow().to_unicode_lossy()),
        other => Err(i.wrong_type_mut("stringp", &other)),
    }
}

fn read_nonincremental_search(
    i: &mut Interp,
    regexp: bool,
) -> Result<String, crate::lisp::error::Flow> {
    let prompt = if regexp { "RE search: " } else { "Search: " };
    let prompt = i.prin1_to_string(&Value::string(prompt)).to_unicode_lossy();
    let history = if regexp {
        "regexp-search-ring"
    } else {
        "search-ring"
    };
    let source = format!(
        "(read-from-minibuffer {} \"\" nil nil '{}' nil t)",
        prompt, history
    );
    match i.eval_str(&source)? {
        Value::Str(text) => Ok(text.borrow().to_unicode_lossy()),
        other => Err(i.wrong_type_mut("stringp", &other)),
    }
}

fn read_isearch_character_by_name(i: &mut Interp) -> Result<String, crate::lisp::error::Flow> {
    let read_char = Value::Sym(i.q("read-char-by-name"));
    let value = i.apply(
        &read_char,
        vec![Value::string(
            "Add character to search (Unicode name or hex): ",
        )],
    )?;
    let Some(character) = value
        .int()
        .and_then(|code| u32::try_from(code).ok())
        .and_then(char::from_u32)
    else {
        return Err(i.wrong_type_mut("characterp", &value));
    };
    Ok(character.to_string())
}

fn read_isearch_emoji(i: &mut Interp) -> Result<String, crate::lisp::error::Flow> {
    let require = Value::Sym(i.q("require"));
    let emoji_feature = Value::Sym(i.q("emoji"));
    i.apply(&require, vec![emoji_feature])?;
    let initialize = Value::Sym(i.q("emoji--init"));
    i.apply(&initialize, Vec::new())?;
    let read_emoji = Value::Sym(i.q("emoji--read-emoji"));
    let result = i.apply(&read_emoji, Vec::new())?;
    let Value::Cons(result) = result else {
        return Err(i.wrong_type_mut("consp", &result));
    };
    let (glyph, derived) = {
        let result = result.borrow();
        (result.car.clone(), result.cdr.clone())
    };
    let emoji = if derived.is_nil() {
        glyph
    } else {
        let mut choices = vec![glyph];
        if let Ok(derived) = derived.list_to_vec() {
            choices.extend(derived);
        }
        let completing_read = Value::Sym(i.q("completing-read"));
        i.apply(
            &completing_read,
            vec![
                Value::string("Select derivation: "),
                Value::list(choices),
                Value::Nil,
                Value::t(),
            ],
        )?
    };
    match emoji {
        Value::Str(text) => Ok(text.borrow().to_unicode_lossy()),
        other => Err(i.wrong_type_mut("stringp", &other)),
    }
}

/// What the isearch driver should do after a key.
pub(super) enum IsearchAction {
    /// Keep reading keys.
    Continue,
    /// Exit, restoring point to the entry position (C-g).
    Abort,
    /// Exit, keeping point and pushing the mark at entry (RET).
    Done,
    /// Run `occur' using the current I-search string, then exit the loop.
    Occur(String),
    /// Start query replacement using the current I-search string.
    QueryReplace(bool),
    /// Highlight all matches for the current I-search string and exit.
    Highlight(String, bool),
    /// Run a command without leaving I-search.
    RunCommand(i128),
    /// Exit and re-dispatch this key as a command.
    ReDispatch(Vec<i128>),
    /// Exit and re-dispatch an event that carries parameters.
    ReDispatchEvent(Value),
}

impl Isearch {
    pub(super) fn new(i: &mut Interp, backward: bool, regexp: bool) -> Isearch {
        let start = i
            .current_buffer_ref()
            .map(|b| b.borrow().point())
            .unwrap_or(0);
        let search_default_mode = i
            .q_soft("search-default-mode")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::Nil);
        let default_regexp = matches!(
            &search_default_mode,
            Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T
        );
        let regexp_function = if !regexp
            && !default_regexp
            && crate::lisp::builtins::data::functionp_val(i, &search_default_mode)
        {
            search_default_mode
        } else {
            Value::Nil
        };
        let regexp = regexp || default_regexp;
        let case_fold = i
            .q_soft("case-fold-search")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::Nil);
        let invisible = i
            .q_soft("search-invisible")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::Nil);
        let lax_whitespace = i
            .q_soft("isearch-lax-whitespace")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol).truthy())
            .unwrap_or(true);
        let regexp_lax_whitespace = i
            .q_soft("isearch-regexp-lax-whitespace")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol).truthy())
            .unwrap_or(false);
        Isearch {
            query: String::new(),
            positions: vec![start],
            spans: vec![(start, start)],
            match_groups: Vec::new(),
            failing: false,
            wrapped: false,
            fail_pos: None,
            case_fold,
            invisible,
            history: Vec::new(),
            start,
            search_origin: start,
            backward,
            regexp,
            regexp_function,
            word_search: false,
            char_fold: false,
            symbol_search: false,
            lax_whitespace,
            regexp_lax_whitespace,
            quote_next: None,
            yank_until_char: false,
            kill_yank_active: false,
            prefix_argument: None,
            keymap_prefix: Vec::new(),
            match_ov: None,
            lazy_ovs: Vec::new(),
            lazy_scan: None,
            submatch_ovs: Vec::new(),
            lazy_count_current: None,
            lazy_count_total: None,
            lazy_count_invisible: None,
            lazy_count_prefix: String::new(),
            lazy_count_suffix: String::new(),
        }
    }

    pub(super) fn cur(&self) -> usize {
        *self.positions.last().unwrap_or(&self.start)
    }

    pub(super) fn go_to(&self, i: &Interp, p: usize) {
        if let Some(b) = i.current_buffer_ref() {
            b.borrow_mut().set_point(p);
        }
    }

    fn save_history(&mut self) {
        self.save_history_with_query(SavedSearchQuery::Length(self.query.len()));
    }

    fn save_replaced_query_history(&mut self) {
        self.save_history_with_query(SavedSearchQuery::Text(self.query.clone()));
    }

    fn save_history_with_query(&mut self, query: SavedSearchQuery) {
        self.history.push(IsearchHistory {
            query,
            positions_len: self.positions.len(),
            spans_len: self.spans.len(),
            match_groups: self.match_groups.clone(),
            failing: self.failing,
            wrapped: self.wrapped,
            fail_pos: self.fail_pos,
            case_fold: self.case_fold.clone(),
            regexp: self.regexp,
            regexp_function: self.regexp_function.clone(),
            word_search: self.word_search,
            char_fold: self.char_fold,
            symbol_search: self.symbol_search,
            lax_whitespace: self.lax_whitespace,
            regexp_lax_whitespace: self.regexp_lax_whitespace,
            invisible: self.invisible.clone(),
            backward: self.backward,
            search_origin: self.search_origin,
            kill_yank_active: self.kill_yank_active,
        });
    }

    fn restore_history(&mut self, i: &Interp) {
        if let Some(previous) = self.history.pop() {
            match previous.query {
                SavedSearchQuery::Length(length) => self.query.truncate(length),
                SavedSearchQuery::Text(text) => self.query = text,
            }
            self.positions.truncate(previous.positions_len);
            self.spans.truncate(previous.spans_len);
            self.match_groups = previous.match_groups;
            self.failing = previous.failing;
            self.wrapped = previous.wrapped;
            self.fail_pos = previous.fail_pos;
            self.case_fold = previous.case_fold;
            self.regexp = previous.regexp;
            self.regexp_function = previous.regexp_function;
            self.word_search = previous.word_search;
            self.char_fold = previous.char_fold;
            self.symbol_search = previous.symbol_search;
            self.lax_whitespace = previous.lax_whitespace;
            self.regexp_lax_whitespace = previous.regexp_lax_whitespace;
            self.invisible = previous.invisible;
            self.backward = previous.backward;
            self.search_origin = previous.search_origin;
            self.kill_yank_active = previous.kill_yank_active;
            self.go_to(i, self.cur());
        }
    }

    fn case_fold_for_search(&mut self, i: &mut Interp) -> bool {
        if matches!(&self.case_fold, Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T)
            && i.q_soft("search-upper-case")
                .is_some_and(|symbol| i.bound_p(symbol) && i.symbol_value(symbol).truthy())
            && let Some(no_upper_case) = i.q_soft("isearch-no-upper-case-p")
            && let Ok(result) = i.apply(
                &Value::Sym(no_upper_case),
                vec![
                    Value::string(self.query.clone()),
                    if self.regexp { Value::t() } else { Value::Nil },
                ],
            )
        {
            self.case_fold = if result.truthy() {
                Value::t()
            } else {
                Value::Nil
            };
        }
        self.case_fold.truthy()
    }

    fn use_previous_search(&mut self, i: &mut Interp) -> bool {
        let ring_symbol = i.q(if self.regexp {
            "regexp-search-ring"
        } else {
            "search-ring"
        });
        let Value::Cons(ring) = i.symbol_value(ring_symbol) else {
            return false;
        };
        let first = ring.borrow().car.clone();
        let Value::Str(text) = first else {
            return false;
        };
        self.query = text.borrow().to_unicode_lossy();
        if let Some(symbol) = i
            .q_soft("isearch-last-case-fold-search")
            .filter(|symbol| i.bound_p(*symbol))
        {
            self.case_fold = i.symbol_value(symbol);
        }
        self.restore_ring_properties(i, &text);
        let pointer = i.q(if self.regexp {
            "regexp-search-ring-yank-pointer"
        } else {
            "search-ring-yank-pointer"
        });
        let _ = i.set_symbol(pointer, Value::Int(0));
        true
    }

    fn restore_ring_properties(&mut self, i: &mut Interp, text: &crate::lisp::value::StrRef) {
        let case_fold = i.q("isearch-case-fold-search");
        let regexp_function = i.q("isearch-regexp-function");
        let Some((_, _, properties)) = i
            .str_props(text)
            .iter()
            .find(|(start, end, _)| *start == 0 && *end > 0)
        else {
            return;
        };
        for pair in properties.chunks_exact(2) {
            match &pair[0] {
                Value::Sym(symbol) if *symbol == case_fold => {
                    self.case_fold = pair[1].clone();
                }
                Value::Sym(symbol) if *symbol == regexp_function => {
                    let function = &pair[1];
                    self.word_search = i.sym_id(function).is_some_and(|id| {
                        i.q_soft("word-search-regexp") == Some(id)
                    });
                    self.char_fold = i.sym_id(function).is_some_and(|id| {
                        i.q_soft("char-fold-to-regexp") == Some(id)
                    });
                    self.symbol_search = i.sym_id(function).is_some_and(|id| {
                        i.q_soft("isearch-symbol-regexp") == Some(id)
                    });
                    self.regexp_function = function.clone();
                }
                _ => {}
            }
        }
    }

    fn regexp_function_value(&self, i: &mut Interp) -> Value {
        if self.word_search {
            Value::Sym(i.q("word-search-regexp"))
        } else if self.char_fold {
            Value::Sym(i.q("char-fold-to-regexp"))
        } else if self.symbol_search {
            Value::Sym(i.q("isearch-symbol-regexp"))
        } else {
            self.regexp_function.clone()
        }
    }

    fn complete_search_ring(
        &self,
        i: &mut Interp,
    ) -> Result<Option<String>, crate::lisp::error::Flow> {
        let ring_symbol = i.q(if self.regexp {
            "regexp-search-ring"
        } else {
            "search-ring"
        });
        let ring = i.symbol_value(ring_symbol);
        let completion_ignore_case = i.q("completion-ignore-case");
        let try_completion = Value::Sym(i.q("try-completion"));
        let depth = i.specbind_depth();
        let result = i
            .specbind(completion_ignore_case, self.case_fold.clone())
            .and_then(|()| {
                i.apply(
                    &try_completion,
                    vec![Value::string(self.query.clone()), ring],
                )
            });
        let result = i.unbind_to(depth).and(result)?;
        match result {
            Value::Nil => Ok(None),
            Value::Sym(symbol) if i.symbol_name(symbol) == "t" => Ok(Some(self.query.clone())),
            Value::Str(text) => Ok(Some(text.borrow().to_unicode_lossy())),
            other => Err(i.wrong_type_mut("stringp", &other)),
        }
    }

    fn update_search_ring(&self, i: &mut Interp) {
        if self.query.is_empty() {
            return;
        }
        let (ring_name, max_name) = if self.regexp {
            ("regexp-search-ring", "regexp-search-ring-max")
        } else {
            ("search-ring", "search-ring-max")
        };
        let ring = i.q(ring_name);
        if !i.bound_p(ring)
            && let Err(flow) = i.set_symbol(ring, Value::Nil)
        {
            report_flow(i, flow);
            return;
        }
        let max_symbol = i.q(max_name);
        let max = if i.bound_p(max_symbol) {
            i.symbol_value(max_symbol)
        } else {
            Value::Int(16)
        };
        let value = Value::string(self.query.clone());
        let mut properties = vec![Value::Sym(i.q("isearch-case-fold-search")), self.case_fold.clone()];
        if !self.regexp {
            properties.push(Value::Sym(i.q("isearch-regexp-function")));
            properties.push(self.regexp_function_value(i));
        }
        let propertize = Value::Sym(i.q("isearch-string-propertize"));
        let add_to_history = Value::Sym(i.q("add-to-history"));
        let delete_duplicates = i.q("history-delete-duplicates");
        let depth = i.specbind_depth();
        let result = i.specbind(delete_duplicates, Value::t()).and_then(|()| {
            let value = i.apply(&propertize, vec![value, Value::list(properties)])?;
            i.apply(
                &add_to_history,
                vec![Value::Sym(ring), value, max, Value::t()],
            )
        });
        match i.unbind_to(depth).and(result) {
            Ok(_) => {}
            Err(flow) => report_flow(i, flow),
        }
        let last_case_fold = i.q("isearch-last-case-fold-search");
        if let Err(flow) = i.set_symbol(last_case_fold, self.case_fold.clone()) {
            report_flow(i, flow);
        }
    }

    fn search_updated_query(&mut self, i: &mut Interp, failure_start: usize) {
        let cur = self.cur();
        let case_fold_search = self.case_fold_for_search(i);
        let hit = if self.positions.len() > 1 {
            let (match_start, match_end) = *self.spans.last().unwrap_or(&(cur, cur));
            if self.backward {
                match isearch_search(
                    i,
                    &self.query,
                    false,
                    self.regexp,
                    self.word_search,
                    self.char_fold,
                    self.symbol_search,
                    &self.regexp_function,
                    true,
                    self.lax_whitespace_enabled(),
                    match_start,
                    case_fold_search,
                    self.invisible.truthy(),
                ) {
                    Some((_, beg, end, groups))
                        if beg == match_start && end <= self.search_origin =>
                    {
                        Some((beg, beg, end, groups))
                    }
                    _ => isearch_search(
                        i,
                        &self.query,
                        true,
                        self.regexp,
                        self.word_search,
                        self.char_fold,
                        self.symbol_search,
                        &self.regexp_function,
                        true,
                        self.lax_whitespace_enabled(),
                        self.search_origin.min(match_end + 1),
                        case_fold_search,
                        self.invisible.truthy(),
                    ),
                }
            } else {
                isearch_search(
                    i,
                    &self.query,
                    false,
                    self.regexp,
                    self.word_search,
                    self.char_fold,
                    self.symbol_search,
                    &self.regexp_function,
                    true,
                    self.lax_whitespace_enabled(),
                    match_start,
                    case_fold_search,
                    self.invisible.truthy(),
                )
            }
        } else {
            isearch_search(
                i,
                &self.query,
                self.backward,
                self.regexp,
                self.word_search,
                self.char_fold,
                self.symbol_search,
                &self.regexp_function,
                true,
                self.lax_whitespace_enabled(),
                self.search_origin,
                case_fold_search,
                self.invisible.truthy(),
            )
        };
        match hit {
            Some((position, beg, end, groups)) => {
                self.positions.push(position);
                self.spans.push((beg, end));
                self.match_groups = groups;
                self.failing = false;
                self.fail_pos = None;
                self.go_to(i, position);
            }
            None => {
                self.failing = true;
                self.fail_pos = Some(failure_start);
            }
        }
    }

    fn search_replaced_query(&mut self, i: &mut Interp, regexp_function_lax: bool) {
        let case_fold_search = self.case_fold_for_search(i);
        match isearch_search(
            i,
            &self.query,
            self.backward,
            self.regexp,
            self.word_search,
            self.char_fold,
            self.symbol_search,
            &self.regexp_function,
            regexp_function_lax,
            self.lax_whitespace_enabled(),
            self.cur(),
            case_fold_search,
            self.invisible.truthy(),
        ) {
            Some((position, beg, end, groups)) => {
                self.positions.push(position);
                self.spans.push((beg, end));
                self.match_groups = groups;
                self.failing = false;
                self.fail_pos = None;
                self.go_to(i, position);
            }
            None => {
                self.failing = true;
                self.fail_pos = Some(0);
            }
        }
    }

    fn append_query_text(&mut self, i: &mut Interp, text: &str) {
        if text.is_empty() {
            return;
        }
        let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
        self.save_history();
        self.query.push_str(text);
        self.search_updated_query(i, failure_start);
    }

    fn append_repeated_query_text(&mut self, i: &mut Interp, text: &str, count: i128) {
        if count <= 1 || text.is_empty() {
            self.append_query_text(i, text);
            return;
        }
        let size = usize::try_from(count)
            .ok()
            .and_then(|count| text.len().checked_mul(count));
        let Some(size) = size.filter(|&size| size <= 0x2000_0000) else {
            let flow = i.error("Memory exhausted--use C-x s then exit and restart Emacs");
            report_flow(i, flow);
            return;
        };
        let mut repeated = String::new();
        if repeated.try_reserve_exact(size).is_err() {
            let flow = i.error("Memory exhausted--use C-x s then exit and restart Emacs");
            report_flow(i, flow);
            return;
        }
        for _ in 0..count {
            repeated.push_str(text);
        }
        self.append_query_text(i, &repeated);
    }

    fn call_lisp_command(&self, i: &mut Interp, name: &str) {
        let command = Value::Sym(i.q(name));
        if let Err(flow) = self.with_lisp_state(i, |i| i.apply(&command, Vec::new())) {
            report_flow(i, flow);
        }
    }

    fn delete_query_char(&mut self, i: &mut Interp) {
        if self.query.is_empty() {
            return;
        }
        self.save_replaced_query_history();
        self.query.pop();
        let anchor = self
            .spans
            .last()
            .map(|span| if self.backward { span.1 } else { span.0 })
            .unwrap_or(self.start);
        self.positions.push(anchor);
        self.spans.push((anchor, anchor));
        self.failing = false;
        self.fail_pos = None;
        self.go_to(i, anchor);
        self.search_replaced_query(i, true);
    }

    fn search_buffer_boundary(&mut self, i: &mut Interp, last: bool) {
        if self.query.is_empty() {
            return;
        }
        self.save_history();
        let (begv, end) = i
            .current_buffer_ref()
            .map(|buffer| {
                let buffer = buffer.borrow();
                (buffer.begv, buffer.text_len())
            })
            .unwrap_or((self.start, self.start));
        let case_fold_search = self.case_fold_for_search(i);
        let hit = isearch_search(
            i,
            &self.query,
            last,
            self.regexp,
            self.word_search,
            self.char_fold,
            self.symbol_search,
            &self.regexp_function,
            false,
            self.lax_whitespace_enabled(),
            if last { end } else { begv },
            case_fold_search,
            self.invisible.truthy(),
        );
        match hit {
            Some((position, beg, end, groups)) => {
                self.positions.push(position);
                self.spans.push((beg, end));
                self.match_groups = groups;
                self.failing = false;
                self.fail_pos = None;
                self.go_to(i, position);
            }
            None => {
                self.failing = true;
                self.fail_pos = Some(0);
            }
        }
    }

    fn repeat_searches(
        &mut self,
        i: &mut Interp,
        backward: bool,
        mut from: Option<usize>,
        mut count: usize,
        failure_start: usize,
        case_fold_search: bool,
    ) {
        if self.query.is_empty() {
            return;
        }
        while count > 0 {
            let found = from.and_then(|from| {
                isearch_search(
                    i,
                    &self.query,
                    backward,
                    self.regexp,
                    self.word_search,
                    self.char_fold,
                    self.symbol_search,
                    &self.regexp_function,
                    false,
                    self.lax_whitespace_enabled(),
                    from,
                    case_fold_search,
                    self.invisible.truthy(),
                )
            });
            match found {
                Some((position, beg, end, groups)) => {
                    self.positions.push(position);
                    self.spans.push((beg, end));
                    self.match_groups = groups;
                    self.failing = false;
                    self.fail_pos = None;
                    self.go_to(i, position);
                    count -= 1;
                    from = if beg == end {
                        after_empty_match(i, position, backward)
                    } else {
                        Some(position)
                    };
                }
                None => {
                    self.failing = true;
                    self.fail_pos = Some(failure_start);
                    break;
                }
            }
        }
    }

    fn regexp_for_query(&self, i: &mut Interp) -> Option<String> {
        let (pattern, regexp) = isearch_search_pattern(
            i,
            &self.query,
            self.regexp,
            self.word_search,
            self.char_fold,
            self.symbol_search,
            &self.regexp_function,
            false,
        )?;
        if regexp {
            return Some(pattern);
        }
        let quote = Value::Sym(i.q("regexp-quote"));
        match i.apply(&quote, vec![Value::string(pattern)]).ok()? {
            Value::Str(pattern) => Some(pattern.borrow().to_unicode_lossy()),
            _ => None,
        }
    }

    fn lax_whitespace_enabled(&self) -> bool {
        if self.regexp {
            self.regexp_lax_whitespace
        } else {
            self.lax_whitespace
        }
    }

    fn toggle_regexp(&mut self, i: &mut Interp) {
        self.save_history();
        self.regexp = !self.regexp;
        self.regexp_function = Value::Nil;
        self.word_search = false;
        self.char_fold = false;
        self.symbol_search = false;
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    fn toggle_word_search(&mut self, i: &mut Interp) {
        self.save_history();
        self.word_search = !self.word_search;
        self.regexp_function = Value::Nil;
        if self.word_search {
            self.regexp = false;
        }
        self.char_fold = false;
        self.symbol_search = false;
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    fn toggle_char_fold(&mut self, i: &mut Interp) {
        self.save_history();
        self.char_fold = !self.char_fold;
        self.regexp_function = Value::Nil;
        if self.char_fold {
            self.regexp = false;
            self.word_search = false;
            self.symbol_search = false;
        }
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    fn toggle_symbol_search(&mut self, i: &mut Interp) {
        self.save_history();
        self.symbol_search = !self.symbol_search;
        self.regexp_function = Value::Nil;
        if self.symbol_search {
            self.regexp = false;
            self.word_search = false;
            self.char_fold = false;
        }
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    fn toggle_lax_whitespace(&mut self, i: &mut Interp) {
        self.save_history();
        if self.regexp {
            self.regexp_lax_whitespace = !self.regexp_lax_whitespace;
        } else {
            self.lax_whitespace = !self.lax_whitespace;
        }
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    fn toggle_invisible(&mut self, i: &mut Interp) {
        self.save_history();
        self.invisible = if self.invisible.truthy() {
            Value::Nil
        } else {
            i.q_soft("search-invisible")
                .filter(|symbol| i.bound_p(*symbol))
                .map(|symbol| i.symbol_value(symbol))
                .filter(Value::truthy)
                .unwrap_or_else(|| Value::Sym(i.q("open")))
        };
        self.failing = false;
        self.fail_pos = None;
        self.search_replaced_query(i, false);
    }

    /// Handle one key event; updates query/point/failing state.
    pub(super) fn step(&mut self, i: &mut Interp, key: i128) -> IsearchAction {
        if !self.keymap_prefix.is_empty() {
            if key == 7 {
                self.keymap_prefix.clear();
            } else {
                return self.lookup_search_key(i, key);
            }
        }
        let cur = self.cur();
        if let Some(count) = self.quote_next.take() {
            if let Some(ch) = isearch_quoted_character(key) {
                self.append_repeated_query_text(i, ch.encode_utf8(&mut [0; 4]), count);
            }
            return IsearchAction::Continue;
        }
        if self.yank_until_char {
            self.yank_until_char = false;
            let Some(delimiter) = isearch_quoted_character(key) else {
                return IsearchAction::ReDispatch(vec![key]);
            };
            let anchor = if self.backward {
                self.spans.last().map(|span| span.1).unwrap_or(cur)
            } else {
                cur
            };
            match isearch_yank_until_char(i, anchor, delimiter) {
                Some(text) if !text.is_empty() => {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.search_updated_query(i, failure_start);
                }
                None => {
                    let message = format!("`{delimiter}' not found");
                    i.set_echo_message_with_properties(
                        EmacsText::from(message.as_str()),
                        Vec::new(),
                    );
                }
                _ => {}
            }
            return IsearchAction::Continue;
        }
        let isearch_allow_prefix = i
            .q_soft("isearch-allow-prefix")
            .map(|symbol| !i.bound_p(symbol) || i.symbol_value(symbol).truthy())
            .unwrap_or(true);
        if isearch_allow_prefix && (key == 21 || key == (CHAR_CTL | 'u' as i128)) {
            self.prefix_argument = Some(SearchPrefix::Universal(
                self.prefix_argument
                    .map(|argument| argument.number().saturating_mul(4))
                    .unwrap_or(4),
            ));
            return IsearchAction::Continue;
        }
        if isearch_allow_prefix {
            if key == (CHAR_META | '-' as i128)
                || key == '-' as i128 && self.prefix_argument.is_some()
            {
                self.prefix_argument = Some(match self.prefix_argument {
                    Some(SearchPrefix::Number(number)) => SearchPrefix::Number(number.saturating_neg()),
                    Some(SearchPrefix::Minus) => SearchPrefix::Universal(1),
                    _ => SearchPrefix::Minus,
                });
                return IsearchAction::Continue;
            }
            let digit_key = key & !CHAR_META;
            if (b'0' as i128..=b'9' as i128).contains(&digit_key)
                && (key & CHAR_META != 0 || self.prefix_argument.is_some())
            {
                let digit = digit_key - b'0' as i128;
                let number = match self.prefix_argument {
                    Some(SearchPrefix::Number(number)) => {
                        number.saturating_mul(10).saturating_add(if number < 0 { -digit } else { digit })
                    }
                    Some(SearchPrefix::Minus) => -digit,
                    _ => digit,
                };
                self.prefix_argument = Some(SearchPrefix::Number(number));
                return IsearchAction::Continue;
            }
        }
        let control = key & !CHAR_META;
        let control = if control & CHAR_CTL != 0 {
            isearch_quoted_character(control).map_or(control, |ch| ch as i128)
        } else {
            control
        };
        if matches!(key, 7 | 13 | 27 | 127)
            || matches!(control, 18 | 19 | 23 | 25)
            || control == 17 && key & CHAR_META == 0
            || control == 26 && key & CHAR_META != 0
            || matches!(control, 28 | 30) && key & CHAR_META == 0
            || [CHAR_META | 'y' as i128, CHAR_META | 'n' as i128, CHAR_META | 'p' as i128]
                .contains(&key)
            || matches!(control, 8 | 9 | 10 | 24) && key & CHAR_META == 0
            || key == (CHAR_SHIFT | ' ' as i128)
            || key == (CHAR_META | 's' as i128)
            || key > 0x110000 && crate::editor::key_name_for(key)
                .is_some_and(|name| matches!(name.as_str(), "help" | "f1"))
            || key == (CHAR_META | '%' as i128)
            || key == (CHAR_META | CHAR_CTL | '%' as i128)
            || (32..0x110000).contains(&key)
        {
            return self.lookup_search_key(i, key);
        }
        self.step_command(i, key)
    }

    fn step_command(&mut self, i: &mut Interp, key: i128) -> IsearchAction {
        if key != 25 && key != (CHAR_META | 'y' as i128) {
            self.kill_yank_active = false;
        }
        let cur = self.cur();
        match key {
            // C-g: undo a failing search back to the last successful state;
            // abort only when the search is currently successful.
            7 => {
                if self.failing {
                    while self.failing && !self.history.is_empty() {
                        self.restore_history(i);
                    }
                    // Every operation that can make the search fail records
                    // a snapshot first. Keep this fallback defensive in case
                    // a future state transition violates that invariant.
                    self.failing = false;
                    self.fail_pos = None;
                    self.go_to(i, self.cur());
                    IsearchAction::Continue
                } else {
                    self.go_to(i, self.start);
                    IsearchAction::Abort
                }
            }
            // RET: accept; mark goes at the entry position.
            13 => {
                if self.query.is_empty()
                    && i.q_soft("search-nonincremental-instead")
                        .map(|symbol| i.symbol_value(symbol).truthy())
                        .unwrap_or(true)
                {
                    match read_nonincremental_search(i, self.regexp) {
                        Ok(query) => {
                            self.query = query;
                            self.failing = false;
                            self.fail_pos = None;
                            self.search_replaced_query(i, false);
                        }
                        Err(flow) => {
                            report_flow(i, flow);
                            self.go_to(i, self.start);
                            return IsearchAction::Abort;
                        }
                    }
                }
                if let Some(b) = i.current_buffer_ref() {
                    b.borrow_mut().set_mark(self.start);
                }
                IsearchAction::Done
            }
            // C-s / C-r: repeat search in that direction from just
            // past (before) the current match.
            c if c == 19
                || c == 18
                || c == (CHAR_META | 19)
                || c == (CHAR_META | 18)
                || c == (CHAR_META | CHAR_CTL | 's' as i128)
                || c == (CHAR_META | CHAR_CTL | 'r' as i128) =>
            {
                let key_back =
                    c == 18 || c == (CHAR_META | 18) || c == (CHAR_META | CHAR_CTL | 'r' as i128);
                let prefix_argument = self.prefix_argument.take().map_or(1, SearchPrefix::number);
                if prefix_argument == 0 {
                    return IsearchAction::Continue;
                }
                let back = if prefix_argument < 0 {
                    !key_back
                } else {
                    key_back
                };
                let repeat_count =
                    usize::try_from(prefix_argument.checked_abs().unwrap_or(i128::MAX))
                        .unwrap_or(usize::MAX);
                let same_direction = back == self.backward;
                let repeat_on_direction_change = i
                    .q_soft("isearch-repeat-on-direction-change")
                    .is_some_and(|symbol| i.bound_p(symbol) && i.symbol_value(symbol).truthy());
                if !same_direction && !repeat_on_direction_change {
                    self.save_history();
                    self.backward = back;
                    let span = self.spans.last().copied().unwrap_or((cur, cur));
                    let point = if back { span.1 } else { span.0 };
                    // Later query extensions in the new direction must
                    // continue from the current match, not the entry point.
                    self.search_origin = point;
                    self.positions.push(point);
                    self.spans.push(span);
                    self.failing = false;
                    self.fail_pos = None;
                    self.go_to(i, point);
                    if repeat_count > 1 {
                        let case_fold_search = self.case_fold_for_search(i);
                        let from = if span.0 == span.1 {
                            after_empty_match(i, point, back)
                        } else {
                            Some(if back { span.0 } else { span.1 })
                        };
                        self.repeat_searches(i, back, from, repeat_count - 1, 0, case_fold_search);
                    }
                    return IsearchAction::Continue;
                }
                let reused_previous =
                    self.query.is_empty() && same_direction && self.use_previous_search(i);
                if self.query.is_empty() {
                    return IsearchAction::Continue;
                }
                self.save_history();
                if !same_direction {
                    let span = self.spans.last().copied().unwrap_or((cur, cur));
                    // Keep the new direction's boundary at the old match.
                    self.search_origin = if back { span.1 } else { span.0 };
                }
                self.backward = back;
                let wrap_enabled = i
                    .q_soft("isearch-wrap-pause")
                    .map(|symbol| {
                        if i.bound_p(symbol) {
                            i.symbol_value(symbol).truthy()
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true);
                let wrapped = self.failing && same_direction && wrap_enabled;
                if wrapped {
                    self.wrapped = true;
                }
                let span = self.spans.last().copied().unwrap_or((cur, cur));
                let from = if wrapped {
                    Some(
                        i.current_buffer_ref()
                            .map(|buffer| {
                                let buffer = buffer.borrow();
                                if back { buffer.zv } else { buffer.begv }
                            })
                            .unwrap_or(cur),
                    )
                } else if !same_direction {
                    Some(if back { span.0 } else { span.1 })
                } else if !reused_previous
                    && !self.failing
                    && self.spans.len() > 1
                    && span == (cur, cur)
                {
                    after_empty_match(i, cur, back)
                } else {
                    Some(cur)
                };
                let failure_start = self.fail_pos.unwrap_or(0);
                let case_fold_search = self.case_fold_for_search(i);
                self.repeat_searches(i, back, from, repeat_count, failure_start, case_fold_search);
                IsearchAction::Continue
            }
            // DEL: unwind one step of the search.
            127 => {
                self.restore_history(i);
                IsearchAction::Continue
            }
            c if c == 17 || c == (CHAR_CTL | 'q' as i128) => {
                self.quote_next = Some(self.prefix_argument.take().map_or(1, SearchPrefix::number));
                IsearchAction::Continue
            }
            c if c == 30 || c == (CHAR_CTL | '^' as i128) => {
                self.call_lisp_command(i, "isearch-toggle-specified-input-method");
                IsearchAction::Continue
            }
            c if c == 28 || c == (CHAR_CTL | '\\' as i128) => {
                self.call_lisp_command(i, "isearch-toggle-input-method");
                IsearchAction::Continue
            }
            c if c == (CHAR_META | CHAR_CTL | 'w' as i128) || c == (CHAR_META | 23) => {
                let anchor = if self.backward {
                    self.spans.last().map(|span| span.1).unwrap_or(cur)
                } else {
                    cur
                };
                if let Some(text) = isearch_yank_symbol_or_char(i, anchor)
                    && !text.is_empty()
                {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.search_updated_query(i, failure_start);
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | CHAR_CTL | 'z' as i128) || c == (CHAR_META | 26) => {
                self.yank_until_char = true;
                IsearchAction::Continue
            }
            c if c == (CHAR_META | CHAR_CTL | 'y' as i128) || c == (CHAR_META | 25) => {
                let anchor = if self.backward {
                    self.spans.last().map(|span| span.1).unwrap_or(cur)
                } else {
                    cur
                };
                if let Some(text) = isearch_yank_char(i, anchor)
                    && !text.is_empty()
                {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.search_updated_query(i, failure_start);
                }
                IsearchAction::Continue
            }
            c if c == 25 || c == (CHAR_CTL | 'y' as i128) => {
                if let Some(text) = isearch_current_kill(i, 0)
                    && !text.is_empty()
                {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.kill_yank_active = true;
                    self.search_updated_query(i, failure_start);
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | 'y' as i128) => {
                let replace_yank = self.kill_yank_active;
                if replace_yank {
                    self.restore_history(i);
                }
                if let Some(text) = isearch_current_kill(i, if replace_yank { 1 } else { 0 })
                    && !text.is_empty()
                {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.kill_yank_active = true;
                    self.search_updated_query(i, failure_start);
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | CHAR_CTL | 'd' as i128) || c == (CHAR_META | 4) => {
                self.delete_query_char(i);
                IsearchAction::Continue
            }
            c if c == (CHAR_META | 9) || c == (CHAR_META | CHAR_CTL | 'i' as i128) => {
                self.save_replaced_query_history();
                match self.complete_search_ring(i) {
                    Ok(Some(query)) => {
                        self.query = query;
                        match edit_isearch_query(i, &self.query, self.regexp) {
                            Ok(query) => {
                                self.query = query;
                                self.failing = false;
                                self.fail_pos = None;
                                self.search_replaced_query(i, false);
                            }
                            Err(flow) => report_flow(i, flow),
                        }
                    }
                    Ok(None) => {}
                    Err(flow) => report_flow(i, flow),
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | '%' as i128) => IsearchAction::QueryReplace(false),
            c if c == (CHAR_META | CHAR_CTL | '%' as i128) => IsearchAction::QueryReplace(true),
            c if c == (CHAR_META | 'p' as i128) || c == (CHAR_META | 'n' as i128) => {
                let advance = c == (CHAR_META | 'n' as i128);
                let ring_symbol = i.q(if self.regexp {
                    "regexp-search-ring"
                } else {
                    "search-ring"
                });
                let ring = i
                    .symbol_value(ring_symbol)
                    .list_to_vec()
                    .unwrap_or_default();
                if !ring.is_empty() {
                    let pointer_symbol = i.q(if self.regexp {
                        "regexp-search-ring-yank-pointer"
                    } else {
                        "search-ring-yank-pointer"
                    });
                    let length = ring.len() as i128;
                    let pointer = i.symbol_value(pointer_symbol).int().unwrap_or(if advance {
                        0
                    } else {
                        -1
                    });
                    let index = (pointer + if advance { -1 } else { 1 }).rem_euclid(length);
                    if let Value::Str(text) = ring[index as usize].clone() {
                        self.save_replaced_query_history();
                        let _ = i.set_symbol(pointer_symbol, Value::Int(index));
                        self.query = text.borrow().to_unicode_lossy();
                        self.restore_ring_properties(i, &text);
                        self.failing = false;
                        self.fail_pos = None;
                        self.search_replaced_query(i, false);
                    }
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | 'e' as i128) => {
                self.save_replaced_query_history();
                match edit_isearch_query(i, &self.query, self.regexp) {
                    Ok(query) => {
                        self.query = query;
                        self.failing = false;
                        self.fail_pos = None;
                        self.search_replaced_query(i, false);
                    }
                    Err(flow) => report_flow(i, flow),
                }
                IsearchAction::Continue
            }
            c if c == 23 || c == (CHAR_CTL | 'w' as i128) => {
                let anchor = if self.backward {
                    self.spans.last().map(|span| span.1).unwrap_or(cur)
                } else {
                    cur
                };
                if let Some(text) = isearch_yank_word_or_char(i, anchor)
                    && !text.is_empty()
                {
                    let failure_start = self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                    self.save_history();
                    let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                    self.query.push_str(&text);
                    self.search_updated_query(i, failure_start);
                }
                IsearchAction::Continue
            }
            c if c == (CHAR_META | 'c' as i128) => {
                self.save_history();
                self.case_fold = if self.case_fold.truthy() {
                    Value::Nil
                } else {
                    Value::Sym(i.q("yes"))
                };
                self.failing = false;
                self.fail_pos = None;
                IsearchAction::Continue
            }
            c if c == (CHAR_META | 'r' as i128) => {
                self.toggle_regexp(i);
                IsearchAction::Continue
            }
            other => self.lookup_search_key(i, other),
        }
    }

    fn non_search_key(&mut self, i: &mut Interp, other: i128) -> IsearchAction {
        self.kill_yank_active = false;
        let option = i
            .q_soft("search-exit-option")
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::t());
        if matches!(&option, Value::Sym(symbol) if i.symbol_name(*symbol) == "append") {
            if let Some(ch) = isearch_quoted_character(other) {
                let failure_start =
                    self.fail_pos.unwrap_or_else(|| self.query.chars().count());
                self.save_history();
                self.query.push(ch);
                self.search_updated_query(i, failure_start);
            }
            IsearchAction::Continue
        } else if matches!(&option, Value::Sym(symbol) if i.symbol_name(*symbol) == "edit")
        {
            self.save_replaced_query_history();
            match edit_isearch_query(i, &self.query, self.regexp) {
                Ok(query) => {
                    self.query = query;
                    self.failing = false;
                    self.fail_pos = None;
                    self.search_replaced_query(i, false);
                }
                Err(flow) => report_flow(i, flow),
            }
            IsearchAction::Continue
        } else if option.is_nil() {
            IsearchAction::RunCommand(other)
        } else {
            if let Some(b) = i.current_buffer_ref() {
                b.borrow_mut().set_mark(self.start);
            }
            IsearchAction::ReDispatch(vec![other])
        }
    }

    fn lookup_search_key(&mut self, i: &mut Interp, key: i128) -> IsearchAction {
        let mut sequence = std::mem::take(&mut self.keymap_prefix);
        sequence.push(key);
        match translation_map_binding(i, "input-decode-map", &sequence, false, &Value::Nil) {
            Ok(Some(KeyTranslation::Prefix(_))) => {
                self.keymap_prefix = sequence;
                return IsearchAction::Continue;
            }
            Ok(Some(KeyTranslation::Sequence(decoded))) => sequence = decoded,
            Ok(Some(KeyTranslation::Events(events))) => {
                if let [event] = events.as_slice()
                    && let Ok(fields) = event.list_to_vec()
                    && let [kind, Value::Str(_)] = fields.as_slice()
                    && i.sym_is(kind, i.q_soft("xterm-paste").unwrap_or(u32::MAX))
                {
                    return self.dispatch_paste(i, event.clone());
                }
            }
            Ok(_) => {}
            Err(flow) => {
                report_flow(i, flow);
                return IsearchAction::Continue;
            }
        }
        let Some(&key) = sequence.last() else {
            return IsearchAction::Continue;
        };
        let events: Vec<_> = sequence.iter()
            .map(|&code| super::key_event_lisp_value(i, code))
            .collect();
        let keys = Value::vector(events.clone());
        let map_symbol = i.q("isearch-mode-map");
        let map = i.symbol_value(map_symbol);
        let lookup = Value::Sym(i.q("lookup-key"));
        let printing = i.q("isearch-printing-char");
        let command = match i.apply(&lookup, vec![map, keys.clone()]) {
            Ok(command) => command,
            Err(flow) => {
                report_flow(i, flow);
                return IsearchAction::Continue;
            }
        };
        if crate::editor::keymap_definition(i, &command).is_some() {
            self.keymap_prefix = sequence;
            return IsearchAction::Continue;
        }
        if command.is_nil() || command.fixnump() {
            return if sequence.len() == 1 {
                self.non_search_key(i, key)
            } else {
                if let Some(buffer) = i.current_buffer_ref() {
                    buffer.borrow_mut().set_mark(self.start);
                }
                IsearchAction::ReDispatch(sequence)
            };
        }
        if !i.sym_is(&command, printing) {
            return self.run_printing_key_binding(i, events, &keys, command);
        }
        self.kill_yank_active = false;
        let count = self.prefix_argument.take().map_or(1, SearchPrefix::number);
        let character = if key == (CHAR_SHIFT | ' ' as i128) {
            Some(' ')
        } else {
            isearch_quoted_character(key)
        };
        let Some(character) = character else {
            return IsearchAction::Continue;
        };
        let text = if character < ' ' {
            character.to_string()
        } else {
            match isearch_input_method_text(i, character as i128) {
                Ok(Some(text)) => text,
                Ok(None) => character.to_string(),
                Err(flow) => {
                    report_flow(i, flow);
                    return IsearchAction::Continue;
                }
            }
        };
        if !text.is_empty() {
            if character >= ' ' {
                finish_transient_input_method(i);
            }
            self.append_repeated_query_text(i, &text, count);
        }
        IsearchAction::Continue
    }

    fn dispatch_paste(&mut self, i: &mut Interp, event: Value) -> IsearchAction {
        let paste = i.q("xterm-paste");
        let keys = Value::vector(vec![Value::Sym(paste)]);
        let map = i.q("isearch-mode-map");
        let lookup = Value::Sym(i.q("lookup-key"));
        let command = match i.apply(&lookup, vec![i.symbol_value(map), keys.clone()]) {
            Ok(command) => command,
            Err(flow) => {
                report_flow(i, flow);
                return IsearchAction::Continue;
            }
        };
        if command.is_nil() || command.fixnump() {
            return IsearchAction::ReDispatchEvent(event);
        }
        let default_command = i.q("isearch-xterm-paste");
        if i.sym_is(&command, default_command)
            && let Ok(fields) = event.list_to_vec()
            && let [_, Value::Str(text)] = fields.as_slice()
        {
            let text = text.borrow().to_unicode_lossy();
            let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
            self.append_query_text(i, &text);
            return IsearchAction::Continue;
        }
        let keys = Value::vector(vec![event.clone()]);
        self.run_printing_key_binding(i, vec![event], &keys, command)
    }

    fn run_printing_key_binding(
        &mut self,
        i: &mut Interp,
        events: Vec<Value>,
        keys: &Value,
        command: Value,
    ) -> IsearchAction {
        for (name, native_key) in [
            ("isearch-exit", 13),
            ("isearch-abort", 7),
            ("isearch-delete-char", 127),
            ("isearch-repeat-backward", 18),
            ("isearch-repeat-forward", 19),
            ("isearch-quote-char", 17),
            ("isearch-yank-word-or-char", 23),
            ("isearch-yank-kill", 25),
            ("isearch-yank-symbol-or-char", CHAR_META | 23),
            ("isearch-yank-char", CHAR_META | 25),
            ("isearch-yank-until-char", CHAR_META | 26),
            ("isearch-yank-pop-only", CHAR_META | 'y' as i128),
            ("isearch-ring-advance", CHAR_META | 'n' as i128),
            ("isearch-ring-retreat", CHAR_META | 'p' as i128),
            ("isearch-toggle-input-method", 28),
            ("isearch-toggle-specified-input-method", 30),
            ("isearch-query-replace", CHAR_META | '%' as i128),
            ("isearch-query-replace-regexp", CHAR_META | CHAR_CTL | '%' as i128),
        ] {
            let symbol = i.q(name);
            if i.sym_is(&command, symbol) {
                return self.step_command(i, native_key);
            }
        }
        self.kill_yank_active = false;
        let toggle_bindings: [(&str, fn(&mut Self, &mut Interp)); 6] = [
            ("isearch-toggle-invisible", Self::toggle_invisible),
            ("isearch-toggle-regexp", Self::toggle_regexp),
            ("isearch-toggle-word", Self::toggle_word_search),
            ("isearch-toggle-symbol", Self::toggle_symbol_search),
            ("isearch-toggle-char-fold", Self::toggle_char_fold),
            ("isearch-toggle-lax-whitespace", Self::toggle_lax_whitespace),
        ];
        for (name, toggle) in toggle_bindings {
            let symbol = i.q(name);
            if i.sym_is(&command, symbol) {
                toggle(self, i);
                return IsearchAction::Continue;
            }
        }
        for (name, at_end) in [
            ("isearch-beginning-of-buffer", false),
            ("isearch-end-of-buffer", true),
        ] {
            let symbol = i.q(name);
            if i.sym_is(&command, symbol) {
                self.search_buffer_boundary(i, at_end);
                return IsearchAction::Continue;
            }
        }
        let yank_line = i.q("isearch-yank-line");
        if i.sym_is(&command, yank_line) {
            let anchor = if self.backward {
                self.spans.last().map(|span| span.1).unwrap_or_else(|| self.cur())
            } else {
                self.cur()
            };
            if let Some(text) = isearch_yank_line(i, anchor) {
                let text = prepare_isearch_yanked_text(i, &text, &self.case_fold, self.regexp);
                self.append_query_text(i, &text);
            }
            return IsearchAction::Continue;
        }
        let occur = i.q("isearch-occur");
        if i.sym_is(&command, occur) {
            return self.regexp_for_query(i).map_or(IsearchAction::Continue, IsearchAction::Occur);
        }
        for (name, lines) in [
            ("isearch-highlight-regexp", false),
            ("isearch-highlight-lines-matching-regexp", true),
        ] {
            let symbol = i.q(name);
            if i.sym_is(&command, symbol) {
                return self.regexp_for_query(i).map_or(IsearchAction::Continue, |pattern| {
                    IsearchAction::Highlight(pattern, lines)
                });
            }
        }
        let name_readers: [(&str, fn(&mut Interp) -> Result<String, crate::lisp::Flow>); 2] = [
            ("isearch-char-by-name", read_isearch_character_by_name),
            ("isearch-emoji-by-name", read_isearch_emoji),
        ];
        for (name, read) in name_readers {
            let symbol = i.q(name);
            if i.sym_is(&command, symbol) {
                match read(i) {
                    Ok(text) => self.append_query_text(i, &text),
                    Err(flow) => report_flow(i, flow),
                }
                return IsearchAction::Continue;
            }
        }
        let help = i.q("isearch-help-for-help");
        if i.sym_is(&command, help) {
            self.call_lisp_command(i, "isearch-help-for-help");
            return IsearchAction::Continue;
        }
        let transient = i.q("isearch-transient-input-method");
        if i.sym_is(&command, transient) {
            self.call_lisp_command(i, "isearch-transient-input-method");
            return IsearchAction::Continue;
        }
        let event = events.last().cloned().unwrap_or(Value::Nil);
        let prefix = self.prefix_argument.take()
            .map_or(Value::Nil, |prefix| prefix.value(i));
        let result = self.with_lisp_state(i, |i| {
            let mark = i.specbind_depth();
            let last_event = i.q("last-command-event");
            let this_command = i.q("this-command");
            let current_prefix = i.q("current-prefix-arg");
            let old_keys = std::mem::replace(&mut i.command_key_events, events.clone());
            let old_raw = std::mem::replace(&mut i.command_raw_key_events, events);
            let old_start = std::mem::replace(&mut i.command_key_start, 0);
            let result = i.specbind(last_event, event)
                .and_then(|()| i.specbind(this_command, command.clone()))
                .and_then(|()| i.specbind(current_prefix, prefix))
                .and_then(|()| i.command_execute_with_keys(&command, keys))
                .map(|_| {
                    let string = i.q("isearch-string");
                    i.symbol_value(string)
                });
            i.command_key_events = old_keys;
            i.command_raw_key_events = old_raw;
            i.command_key_start = old_start;
            i.unbind_to(mark).and(result)
        });
        match result {
            Ok(Value::Str(text)) if text.borrow().to_unicode_lossy() != self.query => {
                self.save_replaced_query_history();
                self.query = text.borrow().to_unicode_lossy();
                self.search_replaced_query(i, false);
            }
            Ok(_) => {}
            Err(flow) => report_flow(i, flow),
        }
        IsearchAction::Continue
    }

    /// Echo-area label, e.g. `Failing I-search backward: foo`.
    pub(super) fn label(&self) -> (String, Option<(usize, usize)>) {
        if self.keymap_prefix.first() == Some(&8) {
            return ("I-search help: ".to_owned(), None);
        }
        if self.yank_until_char {
            return ("Yank until character: ".to_owned(), None);
        }
        let dir = if self.backward { " backward" } else { "" };
        let re = if self.regexp { " regexp" } else { "" };
        let status = if self.failing { "Failing " } else { "" };
        let wrapped = if self.wrapped {
            if self.failing { "wrapped " } else { "Wrapped " }
        } else {
            ""
        };
        let prefix = format!(
            "{}{}{}I-search{}{}: ",
            self.lazy_count_prefix, status, wrapped, dir, re
        );
        let prefix_length = prefix.chars().count();
        let query_length = self.query.chars().count();
        let failure = self.failing.then(|| {
            (
                prefix_length + self.fail_pos.unwrap_or(0).min(query_length),
                prefix_length + query_length,
            )
        });
        (
            format!("{prefix}{}{}", self.query, self.lazy_count_suffix),
            failure,
        )
    }

    /// Call a user-supplied `isearch-message-function' with the Lisp-visible
    /// search state bound for the duration of the callback.
    pub(super) fn call_message_function(&self, i: &mut Interp) -> bool {
        let Some(symbol) = i.q_soft("isearch-message-function") else {
            return false;
        };
        if !i.bound_p(symbol) {
            return false;
        }
        let function = i.symbol_value(symbol);
        if !function.truthy() {
            return false;
        }

        let result = self.with_lisp_state(i, |i| i.apply(&function, Vec::new()));
        if let Err(flow) = result {
            report_flow(i, flow);
        }
        true
    }

    pub(super) fn run_lisp_hook(&self, i: &mut Interp, name: &str) {
        let result = self.with_lisp_state(i, |i| {
            crate::lisp::builtins::evalfn::safe_call_hook(i, name)
        });
        if let Err(flow) = result {
            report_flow(i, flow);
        }
    }

    pub(super) fn run_end_hook(&self, i: &mut Interp, quit: bool) {
        let mark = i.specbind_depth();
        if let Some(symbol) = i.q_soft("isearch-mode-end-hook-quit")
            && i.bound_p(symbol)
            && let Err(flow) = i.specbind(symbol, if quit { Value::t() } else { Value::Nil })
        {
            let flow = i.unbind_to(mark).err().unwrap_or(flow);
            report_flow(i, flow);
            return;
        }
        self.run_lisp_hook(i, "isearch-mode-end-hook");
        if let Err(flow) = i.unbind_to(mark) {
            report_flow(i, flow);
        }
    }

    fn with_lisp_state<T>(
        &self,
        i: &mut Interp,
        action: impl FnOnce(&mut Interp) -> Result<T, crate::lisp::error::Flow>,
    ) -> Result<T, crate::lisp::error::Flow> {
        let mark = i.specbind_depth();
        let (match_start, match_end) = self
            .spans
            .last()
            .copied()
            .unwrap_or((self.start, self.start));
        let regexp_function = self.regexp_function_value(i);
        let input_method_function = i
            .q_soft("input-method-function")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::Nil);
        let bindings = [
            ("isearch-string", Value::string(self.query.clone())),
            ("isearch-message", Value::string(self.query.clone())),
            (
                "isearch-forward",
                if self.backward {
                    Value::Nil
                } else {
                    Value::t()
                },
            ),
            (
                "isearch-regexp",
                if self.regexp { Value::t() } else { Value::Nil },
            ),
            ("isearch-regexp-function", regexp_function),
            ("isearch-case-fold-search", self.case_fold.clone()),
            ("isearch-invisible", self.invisible.clone()),
            (
                "isearch-lax-whitespace",
                if self.lax_whitespace {
                    Value::t()
                } else {
                    Value::Nil
                },
            ),
            (
                "isearch-regexp-lax-whitespace",
                if self.regexp_lax_whitespace {
                    Value::t()
                } else {
                    Value::Nil
                },
            ),
            ("isearch-input-method-function", input_method_function),
            (
                "isearch-success",
                if self.failing { Value::Nil } else { Value::t() },
            ),
            (
                "isearch-wrapped",
                if self.wrapped { Value::t() } else { Value::Nil },
            ),
            (
                "isearch-lazy-count-current",
                self.lazy_count_current
                    .map(|count| Value::Int(count as i128))
                    .unwrap_or(Value::Nil),
            ),
            (
                "isearch-lazy-count-total",
                self.lazy_count_total
                    .map(|count| Value::Int(count as i128))
                    .unwrap_or(Value::Nil),
            ),
            (
                "isearch-lazy-count-invisible",
                self.lazy_count_invisible
                    .map(|count| Value::Int(count as i128))
                    .unwrap_or(Value::Nil),
            ),
            ("isearch-error", Value::Nil),
            (
                "isearch-other-end",
                Value::Int(
                    (if self.backward {
                        match_end
                    } else {
                        match_start
                    }) as i128
                        + 1,
                ),
            ),
        ];
        for (name, value) in bindings {
            let forced_variable = matches!(
                name,
                "isearch-wrapped"
                    | "isearch-lazy-count-current"
                    | "isearch-lazy-count-total"
                    | "isearch-lazy-count-invisible"
            );
            let symbol = if forced_variable {
                i.q(name)
            } else {
                let Some(symbol) = i.q_soft(name) else {
                    continue;
                };
                symbol
            };
            if !forced_variable && !i.bound_p(symbol) {
                continue;
            }
            if let Err(flow) = i.specbind(symbol, value) {
                return match i.unbind_to(mark) {
                    Ok(()) => Err(flow),
                    Err(cleanup) => Err(cleanup),
                };
            }
        }
        let result = action(i);
        i.unbind_to(mark).and(result)
    }

    /// One `apply' of a Lisp helper; errors are ignored (highlighting
    /// must never break the search itself).
    pub(super) fn call(i: &mut Interp, name: &str, args: Vec<Value>) {
        let f = match i.q_soft(name) {
            Some(s) => Value::Sym(s),
            None => return,
        };
        let _ = i.apply(&f, args);
    }

    /// Delete the highlight overlays (`isearch-dehighlight').
    pub(super) fn clear(&mut self, i: &mut Interp) {
        self.lazy_scan = None;
        if let Some(ov) = self.match_ov.take() {
            Self::call(i, "delete-overlay", vec![ov]);
        }
        for ov in self.lazy_ovs.drain(..) {
            Self::call(i, "delete-overlay", vec![ov]);
        }
        for ov in self.submatch_ovs.drain(..) {
            Self::call(i, "delete-overlay", vec![ov]);
        }
    }

    fn clear_lazy_count(&mut self) {
        self.lazy_count_current = None;
        self.lazy_count_total = None;
        self.lazy_count_invisible = None;
        self.lazy_count_prefix.clear();
        self.lazy_count_suffix.clear();
    }

    fn format_lazy_count(
        i: &mut Interp,
        format_name: &str,
        default_format: Option<&str>,
        current: usize,
        total: usize,
        invisible: Option<usize>,
        backward: bool,
    ) -> String {
        let format_value = i
            .q_soft(format_name)
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or_else(|| default_format.map(Value::string).unwrap_or(Value::Nil));
        if format_value.is_nil() {
            return String::new();
        }

        let format_function = Value::Sym(i.q("format"));
        let current = if backward && current > 0 {
            total.saturating_sub(current).saturating_add(1)
        } else {
            current
        };
        let mut total_value = Value::Int(total as i128);
        if let Some(invisible) = invisible {
            let invisible_format = i
                .q_soft("lazy-count-invisible-format")
                .filter(|symbol| i.bound_p(*symbol))
                .map(|symbol| i.symbol_value(symbol))
                .unwrap_or_else(|| Value::string(" (invisible %s)"));
            if !invisible_format.is_nil()
                && let Ok(Value::Str(suffix)) = i.apply(
                    &format_function,
                    vec![invisible_format, Value::Int(invisible as i128)],
                )
            {
                total_value =
                    Value::string(format!("{total}{}", suffix.borrow().to_unicode_lossy()));
            }
        }

        match i.apply(
            &format_function,
            vec![format_value, Value::Int(current as i128), total_value],
        ) {
            Ok(Value::Str(value)) => value.borrow().to_unicode_lossy(),
            _ => String::new(),
        }
    }

    fn update_lazy_count(&mut self, i: &mut Interp, span: (usize, usize), restore: usize) {
        self.clear_lazy_count();
        let count_enabled = i
            .q_soft("isearch-lazy-count")
            .filter(|symbol| i.bound_p(*symbol))
            .map(|symbol| i.symbol_value(symbol).truthy())
            .unwrap_or(false);
        if !count_enabled || self.query.is_empty() || self.failing {
            return;
        }

        let (begv, zv) = i
            .current_buffer_ref()
            .map(|buffer| {
                let buffer = buffer.borrow();
                (buffer.begv, buffer.zv)
            })
            .unwrap_or((self.start, self.start));
        let case_fold_search = self.case_fold_for_search(i);
        let mut pos = begv;
        let mut total = 0usize;
        let mut current_forward = 0usize;
        let mut invisible = 0usize;
        while pos <= zv {
            let Some((_, beg, end, _)) = isearch_search(
                i,
                &self.query,
                false,
                self.regexp,
                self.word_search,
                self.char_fold,
                self.symbol_search,
                &self.regexp_function,
                false,
                self.lax_whitespace_enabled(),
                pos,
                case_fold_search,
                true,
            ) else {
                break;
            };
            if beg > zv || end > zv {
                break;
            }
            total = total.saturating_add(1);
            if (beg, end) == span {
                current_forward = total;
            }
            if isearch_span_invisible(i, beg, end) {
                invisible = invisible.saturating_add(1);
            }
            let next = if beg == end {
                end.saturating_add(1)
            } else {
                end
            };
            if next <= pos {
                break;
            }
            pos = next;
        }
        self.go_to(i, restore);
        let current = current_forward;
        let invisible = (invisible > 0).then_some(invisible);
        self.lazy_count_current = Some(current);
        self.lazy_count_total = Some(total);
        self.lazy_count_invisible = invisible;
        self.lazy_count_prefix = Self::format_lazy_count(
            i,
            "lazy-count-prefix-format",
            Some("%s/%s "),
            current,
            total,
            invisible,
            self.backward,
        );
        self.lazy_count_suffix = Self::format_lazy_count(
            i,
            "lazy-count-suffix-format",
            None,
            current,
            total,
            invisible,
            self.backward,
        );
    }

    /// Rebuild the highlight overlays after each key like GNU's
    /// `isearch-highlight'/`isearch-lazy-highlight-search':
    /// `isearch' face + priority 1001 on the current match,
    /// `lazy-highlight' + priority 1000 + `window' on the other
    /// matches visible in the selected window.  `isearch.el' isn't
    /// booted, so the faces resolve through render_grid's
    /// compiled-in fallbacks.
    pub(super) fn refresh_overlays(&mut self, i: &mut Interp) {
        // Where the last key left point (an abort may have moved it
        // off the match); the lazy scan below must restore exactly
        // this afterwards.
        let restore = i
            .current_buffer_ref()
            .map(|b| b.borrow().point())
            .unwrap_or(self.cur());
        for ov in self.lazy_ovs.drain(..) {
            Self::call(i, "delete-overlay", vec![ov]);
        }
        self.lazy_scan = None;
        for ov in self.submatch_ovs.drain(..) {
            Self::call(i, "delete-overlay", vec![ov]);
        }
        let span = *self.spans.last().unwrap_or(&(self.start, self.start));
        // No highlight while the query is empty (GNU shows nothing
        // until the first char); a failing search keeps the last
        // match highlighted like GNU does.  `search-highlight' gates
        // the current match, `isearch-lazy-highlight' the rest —
        // both unbound → default t.
        let hl_on = i
            .q_soft("search-highlight")
            .map(|s| i.symbol_value(s).truthy())
            .unwrap_or(true);
        let lazy_on = i
            .q_soft("isearch-lazy-highlight")
            .map(|s| i.symbol_value(s).truthy())
            .unwrap_or(true);
        let active = !self.query.is_empty() && span.0 < span.1 && hl_on;
        if !self.query.is_empty() && span.0 < span.1 && !self.failing && lazy_on {
            self.update_lazy_count(i, span, restore);
        } else {
            self.clear_lazy_count();
        }
        match (self.match_ov.clone(), active) {
            (Some(ov), true) => {
                Self::call(
                    i,
                    "move-overlay",
                    vec![
                        ov,
                        Value::Int(span.0 as i128 + 1),
                        Value::Int(span.1 as i128 + 1),
                    ],
                );
            }
            (None, true) => {
                let f = Value::Sym(i.q("make-overlay"));
                if let Ok(ov) = i.apply(
                    &f,
                    vec![
                        Value::Int(span.0 as i128 + 1),
                        Value::Int(span.1 as i128 + 1),
                    ],
                ) {
                    let pri = Value::Sym(i.q("priority"));
                    let face = Value::Sym(i.q("face"));
                    let isearch = Value::Sym(i.q("isearch"));
                    Self::call(i, "overlay-put", vec![ov.clone(), pri, Value::Int(1001)]);
                    Self::call(i, "overlay-put", vec![ov.clone(), face, isearch]);
                    self.match_ov = Some(ov);
                }
            }
            (Some(ov), false) => {
                Self::call(i, "delete-overlay", vec![ov]);
                self.match_ov = None;
            }
            (None, false) => {}
        }

        // GNU's `isearch-highlight' overlays each captured subexpression
        // above the whole-match overlay.  Match positions are kept in the
        // search state because the lazy-highlight scan below performs more
        // regexp searches and overwrites Lisp's live match-data.
        let submatches_on = i
            .q_soft("search-highlight-submatches")
            .map(|s| i.symbol_value(s).truthy())
            .unwrap_or(true);
        let groups_match_span = self
            .match_groups
            .first()
            .copied()
            .flatten()
            .is_some_and(|group_zero| group_zero == span);
        if self.regexp && submatches_on && groups_match_span {
            let facep = Value::Sym(i.q("facep"));
            let mut group = 0usize;
            for (beg, end) in self.match_groups.iter().skip(1).flatten() {
                group += 1;
                let face_name = format!("isearch-group-{group}");
                let face = i.q_soft(&face_name).filter(|face| {
                    i.apply(&facep, vec![Value::Sym(*face)])
                        .is_ok_and(|value| value.truthy())
                });
                let face = match face {
                    Some(face) => face,
                    None => {
                        // Like GNU, recycle the known group faces when a
                        // higher-numbered face has not been defined.
                        group = 1;
                        i.q("isearch-group-1")
                    }
                };
                let make_overlay = Value::Sym(i.q("make-overlay"));
                let Ok(ov) = i.apply(
                    &make_overlay,
                    vec![Value::Int(*beg as i128 + 1), Value::Int(*end as i128 + 1)],
                ) else {
                    continue;
                };
                let face_property = Value::Sym(i.q("face"));
                let priority = Value::Sym(i.q("priority"));
                Self::call(
                    i,
                    "overlay-put",
                    vec![ov.clone(), face_property, Value::Sym(face)],
                );
                Self::call(
                    i,
                    "overlay-put",
                    vec![ov.clone(), priority, Value::Int(1002)],
                );
                self.submatch_ovs.push(ov);
            }
        }
        if !active || self.failing || !lazy_on {
            return;
        }
        let sw = Value::Sym(i.q("selected-window"));
        let wv = match i.apply(&sw, vec![]) {
            Ok(v) => v,
            Err(_) => return,
        };
        let ws_sym = i.q("window-start");
        let we_sym = i.q("window-end");
        let wstart = i
            .apply(&Value::Sym(ws_sym), vec![wv.clone()])
            .ok()
            .and_then(|v| v.int())
            .unwrap_or(1)
            .max(1) as usize;
        let wend = i
            .apply(&Value::Sym(we_sym), vec![wv.clone(), Value::t()])
            .ok()
            .and_then(|v| v.int())
            .map(|n| n.max(1) as usize)
            .unwrap_or(usize::MAX);
        let max_at_a_time = i
            .q_soft("lazy-highlight-max-at-a-time")
            .map(|symbol| i.symbol_value(symbol))
            .and_then(|value| value.int())
            .map(|limit| usize::try_from(limit.max(1)).unwrap_or(usize::MAX))
            .unwrap_or(usize::MAX);
        let no_delay_length = i
            .q_soft("lazy-highlight-no-delay-length")
            .filter(|symbol| i.bound_p(*symbol))
            .and_then(|symbol| i.symbol_value(symbol).int())
            .unwrap_or(3)
            .max(0) as usize;
        let initial_delay = if self.query.chars().count() < no_delay_length {
            isearch_delay_seconds(i, "lazy-highlight-initial-delay", 0.25)
        } else {
            0.0
        };
        let interval =
            isearch_delay_duration(isearch_delay_seconds(i, "lazy-highlight-interval", 0.0));
        let delay = isearch_delay_duration(initial_delay);
        let now = std::time::Instant::now();
        self.lazy_scan = Some(LazyHighlightScan {
            position: wstart,
            window_end: wend,
            current_span: span,
            window: wv,
            next_at: now.checked_add(delay).unwrap_or(now),
            interval,
            max_at_a_time,
        });
        if delay.is_zero() {
            self.update_lazy_highlights(i);
        }
    }

    /// Add the next visible lazy-highlight batch when its timer is due.
    /// Positive intervals yield after each match so the command loop can
    /// process input between updates; an interval of zero preserves the
    /// existing immediate batch behavior.
    pub(super) fn update_lazy_highlights(&mut self, i: &mut Interp) -> bool {
        let Some(mut scan) = self.lazy_scan.take() else {
            return false;
        };
        let now = std::time::Instant::now();
        if now < scan.next_at {
            self.lazy_scan = Some(scan);
            return false;
        }

        let restore = i
            .current_buffer_ref()
            .map(|buffer| buffer.borrow().point())
            .unwrap_or(self.cur());
        let mut count = 0usize;
        let mut highlighted = false;
        let batch_limit = if scan.interval.is_zero() {
            scan.max_at_a_time
        } else {
            1
        };
        let case_fold_search = self.case_fold.truthy();
        let pri = Value::Sym(i.q("priority"));
        let face = Value::Sym(i.q("face"));
        let lazy = Value::Sym(i.q("lazy-highlight"));
        let winprop = Value::Sym(i.q("window"));
        while count < batch_limit {
            let Some((_, beg, end, _)) = isearch_search(
                i,
                &self.query,
                false,
                self.regexp,
                self.word_search,
                self.char_fold,
                self.symbol_search,
                &self.regexp_function,
                false,
                self.lax_whitespace_enabled(),
                scan.position,
                case_fold_search,
                self.invisible.truthy(),
            ) else {
                scan.position = scan.window_end;
                break;
            };
            if beg >= scan.window_end || end <= beg {
                scan.position = scan.window_end;
                break;
            }
            scan.position = end;
            if (beg, end) == scan.current_span {
                continue;
            }
            let make_overlay = Value::Sym(i.q("make-overlay"));
            let Ok(overlay) = i.apply(
                &make_overlay,
                vec![Value::Int(beg as i128 + 1), Value::Int(end as i128 + 1)],
            ) else {
                scan.position = scan.window_end;
                break;
            };
            Self::call(
                i,
                "overlay-put",
                vec![overlay.clone(), pri.clone(), Value::Int(1000)],
            );
            Self::call(
                i,
                "overlay-put",
                vec![overlay.clone(), face.clone(), lazy.clone()],
            );
            Self::call(
                i,
                "overlay-put",
                vec![overlay.clone(), winprop.clone(), scan.window.clone()],
            );
            self.lazy_ovs.push(overlay);
            highlighted = true;
            count += 1;
        }
        self.go_to(i, restore);

        if scan.position < scan.window_end {
            let now = std::time::Instant::now();
            scan.next_at = now.checked_add(scan.interval).unwrap_or(now);
            self.lazy_scan = Some(scan);
        }
        highlighted
    }
}

/// Incremental search loop (C-s / C-r). Reads keys directly until the
/// search exits via RET, C-g, or a non-search key (which is then
/// re-dispatched as a command, like Emacs).
fn run_isearch_highlight(i: &mut Interp, pattern: String, case_fold: Value, spaces: Value, lines: bool) {
    let depth = i.specbind_depth();
    let result = (|| {
        let case_fold_search = i.q("case-fold-search");
        i.specbind(case_fold_search, case_fold)?;
        let search_upper_case = i.q("search-upper-case");
        i.specbind(search_upper_case, Value::Nil)?;
        let search_spaces_regexp = i.q("search-spaces-regexp");
        i.specbind(search_spaces_regexp, spaces)?;
        let require = Value::Sym(i.q("require"));
        let hi_lock = Value::Sym(i.q("hi-lock"));
        i.apply(&require, vec![hi_lock])?;
        let read_face = Value::Sym(i.q("hi-lock-read-face-name"));
        let face = i.apply(&read_face, Vec::new())?;
        let highlight = Value::Sym(i.q(if lines {
            "highlight-lines-matching-regexp"
        } else {
            "highlight-regexp"
        }));
        i.apply(&highlight, vec![Value::string(pattern), face])?;
        Ok(())
    })();
    match i.unbind_to(depth).and(result) {
        Ok(()) => {}
        Err(flow) => report_flow(i, flow),
    }
}

pub(super) fn isearch_loop<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    backward: bool,
    regexp: bool,
) -> io::Result<()> {
    let search_buffer = i.current_buffer;
    let mut st = Isearch::new(i, backward, regexp);
    let mode_symbol = i.q("isearch-mode");
    if let Err(flow) = i.set_symbol(mode_symbol, Value::string(" Isearch")) {
        if i.macro_replaying || i.macro_strict {
            i.discard_active_macro_keys();
            i.macro_pending_flow = Some(flow);
        } else {
            report_flow(i, flow);
        }
        return Ok(());
    }
    st.run_lisp_hook(i, "isearch-mode-hook");
    let mut render_needed = true;
    let mut message_needed = true;
    let mut update_hook_needed = true;
    let mut end_hook_quit = false;
    let mut edit_click_pending = false;
    let input_error = loop {
        if i.current_buffer != search_buffer {
            break None;
        }
        let event_activity = match crate::lisp::eval::threads::yield_now(i).and_then(|ran_thread| {
            crate::lisp::builtins::evalfn::thread_wait_events(i)
                .map(|ran_events| ran_thread || ran_events)
        }) {
            Ok(activity) => activity,
            Err(flow) => {
                report_flow(i, flow);
                st.clear(i);
                break None;
            }
        };
        let window_activity = match crate::editor::changes::run(i) {
            Ok(activity) => activity,
            Err(flow) => {
                report_flow(i, flow);
                true
            }
        };
        if i.current_buffer != search_buffer {
            break None;
        }
        let render_on_idle = term.borrow().render_on_idle();
        let render_requested = term.borrow_mut().take_render_request();
        render_needed |= event_activity || window_activity || render_on_idle || render_requested;
        render_needed |= st.update_lazy_highlights(i);
        if render_needed {
            if message_needed {
                if !st.call_message_function(i) {
                    let (label, failure_range) = st.label();
                    let properties = failure_range
                        .map(|(start, end)| {
                            vec![(
                                start,
                                end,
                                vec![
                                    Value::Sym(i.q("face")),
                                    Value::Sym(i.q("isearch-fail")),
                                ],
                            )]
                        })
                        .unwrap_or_default();
                    i.set_echo_message_with_properties(EmacsText::from(label.as_str()), properties);
                }
                message_needed = false;
            }
            if update_hook_needed {
                st.run_lisp_hook(i, "isearch-update-post-hook");
                update_hook_needed = false;
            }
            let label = i.echo_message.to_unicode_lossy();
            if let Err(flow) = term.borrow_mut().run_pre_redisplay_functions(i) {
                report_flow(i, flow);
            }
            if let Err(flow) = crate::editor::changes::run(i) {
                report_flow(i, flow);
            }
            if let Err(flow) = super::super::prepare_native_menus(i) {
                report_flow(i, flow);
            }
            let mut t = term.borrow_mut();
            let _ = t.render_mut(i);
            let _ = t.draw_echo_message_with_state(i, &label);
            render_needed = false;
        }
        let input = if i.macro_replaying {
            match i.pop_macro_replay_key() {
                Some((key, None)) => Some(InputEvent::Key(key)),
                Some(event @ (_, Some(_))) => {
                    i.macro_replay.push_front(event);
                    let index = i.q("executing-kbd-macro-index");
                    let consumed = i.symbol_value(index).int().unwrap_or(1);
                    i.store_internal_value(index, Value::Int(consumed - 1));
                    break None;
                }
                // The macro is finished. The outer command loop or
                // `kbd-macro-termination-hook' handles the next state.
                None => break None,
            }
        } else if let Some(input) = i.pending_frontend_input.pop_front() {
            Some(input)
        } else {
            match term.borrow_mut().poll_key_or_mouse(Duration::from_millis(50)) {
                Ok(input) => input,
                Err(error) => break Some(error),
            }
        };
        apply_frame_selection(term, i);
        super::sync_mouse_absolute_pixel_position(term, i);
        match super::sync_nested_frame_geometry(term, i) {
            Ok(changed) => render_needed |= changed,
            Err(flow) => report_flow(i, flow),
        }
        if i.current_buffer != search_buffer {
            if let Some(input) = input {
                i.pending_frontend_input.push_front(input);
            }
            break None;
        }
        let recorded_physical_key = !i.macro_replaying && matches!(input, Some(InputEvent::Key(_)));
        let action = match input {
            Some(InputEvent::TerminalPaste { frame_id, bytes }) => {
                if frame_id.is_some_and(|frame_id| !super::select_input_frame(i, frame_id)) {
                    continue;
                }
                super::record_terminal_paste(i, &bytes);
                match super::terminal_paste_event(i, &bytes) {
                    Ok(event) => st.dispatch_paste(i, event),
                    Err(flow) => {
                        report_flow(i, flow);
                        continue;
                    }
                }
            }
            input => {
                let key = match input {
                    Some(InputEvent::Key(key)) => key,
                    Some(input @ (InputEvent::NativeService { .. } | InputEvent::OpenFiles(_))) => {
                        i.pending_frontend_input.push_front(input);
                        st.update_search_ring(i);
                        break None;
                    }
                    Some(InputEvent::SystemSleep { sleeping }) => {
                        if let Err(flow) = super::dispatch_system_sleep_event(i, sleeping) {
                            report_flow(i, flow);
                        }
                        continue;
                    }
                    Some(InputEvent::Xwidget(notice)) => {
                        if let Err(flow) = crate::lisp::builtins::xwidget::dispatch(i, notice) {
                            report_flow(i, flow);
                        }
                        continue;
                    }
                    Some(InputEvent::Text(text) | InputEvent::ReplaceText { text, .. }) => {
                        let mut characters = text.chars();
                        let Some(first) = characters.next() else {
                            continue;
                        };
                        for character in characters.rev() {
                            term.borrow_mut().unread(character as i128);
                        }
                        first as i128
                    }
                    Some(InputEvent::MouseDown(mouse)) => {
                        edit_click_pending = mouse.button == MouseButton::Left
                            && mouse.click_count == 1
                            && mouse.modifiers == 0
                            && mouse.start.area.is_none()
                            && i.selected_frame.as_ref().is_some_and(|frame| {
                                frame.borrow().minibuffer.as_ref().is_some_and(|window| {
                                    let window = window.borrow();
                                    !window.dead
                                        && mouse
                                            .start
                                            .window_id
                                            .map_or(window.buffer == mouse.start.buffer_id, |id| {
                                                id == window.id
                                            })
                                })
                            });
                        if !edit_click_pending
                            && let Err(error) = dispatch_isearch_mouse(term, i, InputEvent::MouseDown(mouse))
                        {
                            break Some(error);
                        }
                        continue;
                    }
                    Some(InputEvent::Mouse(mouse)) => {
                        // GNU waits for and swallows the release before opening the
                        // edit minibuffer, so it cannot move point in the new prompt.
                        let edit = std::mem::take(&mut edit_click_pending);
                        if edit && mouse.button == MouseButton::Left {
                            CHAR_META | 'e' as i128
                        } else {
                            if let Err(error) = dispatch_isearch_mouse(term, i, InputEvent::Mouse(mouse)) {
                                break Some(error);
                            }
                            continue;
                        }
                    }
                    Some(input @ InputEvent::TouchEnd { .. }) => {
                        if let Err(error) = dispatch_isearch_mouse(term, i, input) {
                            break Some(error);
                        }
                        continue;
                    }
                    _ => continue,
                };
                if i.macro_replaying || recorded_physical_key {
                    let event = super::key_event_lisp_value(i, key);
                    crate::editor::set_keyboard_event_frame(i, i.macro_replaying);
                    let last_input = i.q("last-input-event");
                    i.store_internal_value(last_input, event.clone());
                    crate::editor::record_recent_input_event(i, event);
                    let defining = i.q("defining-kbd-macro");
                    if recorded_physical_key && i.symbol_value(defining).truthy()
                        && !crate::editor::input_recording_inhibited(i)
                    {
                        i.kbd_macro_events.push(Value::Int(key));
                    }
                }
                st.step(i, key)
            }
        };
        if i.current_buffer != search_buffer {
            break None;
        }
        if !st.keymap_prefix.is_empty() {
            continue;
        }
        message_needed = true;
        update_hook_needed = true;
        // Rebuild the isearch/lazy-highlight overlays so the next
        // render paints the matches (GNU: isearch-update →
        // isearch-highlight + lazy-highlight).
        st.refresh_overlays(i);
        render_needed = true;
        match action {
            IsearchAction::Continue => {}
            IsearchAction::Abort => {
                end_hook_quit = true;
                break None;
            }
            IsearchAction::Done => {
                st.update_search_ring(i);
                break None;
            }
            IsearchAction::RunCommand(other) => {
                let event = super::key_event_lisp_value(i, other);
                let seq = Value::vector(vec![event.clone()]);
                if let LookupResult::Command(cmd) = lookup_command(i, &seq) {
                    let prefix = st.prefix_argument.take().map_or(Value::Nil, |arg| arg.value(i));
                    let depth = i.specbind_depth();
                    let current_prefix = i.q("current-prefix-arg");
                    let last_event = i.q("last-command-event");
                    let result = i.specbind(current_prefix, prefix)
                        .and_then(|()| i.specbind(last_event, event))
                        .and_then(|()| i.command_execute_with_keys(&cmd, &seq));
                    match i.unbind_to(depth).and(result) {
                        Ok(_) => post_command_undo_boundary(i),
                        Err(flow) => report_flow(i, flow),
                    }
                }
                if i.current_buffer != search_buffer {
                    break None;
                }
                if let Some(buffer) = i.current_buffer_ref()
                    && buffer.borrow().point() != st.cur()
                {
                    let point = buffer.borrow().point();
                    st.save_history();
                    st.search_origin = point;
                    st.positions.push(point);
                    st.spans.push((point, point));
                    st.match_groups.clear();
                    st.failing = false;
                    st.fail_pos = None;
                }
                st.refresh_overlays(i);
            }
            action @ (IsearchAction::ReDispatch(_) | IsearchAction::ReDispatchEvent(_)) => {
                let (sequence, recorded) = match action {
                    IsearchAction::ReDispatch(keys) => (
                        keys.into_iter().map(|key| super::key_event_lisp_value(i, key)).collect(),
                        recorded_physical_key,
                    ),
                    IsearchAction::ReDispatchEvent(event) => (vec![event], true),
                    _ => unreachable!(),
                };
                st.update_search_ring(i);
                st.clear(i);
                let mode_symbol = i.q("isearch-mode");
                let _ = i.set_symbol(mode_symbol, Value::Nil);
                st.run_end_hook(i, false);
                if let Some(prefix) = st.prefix_argument.take() {
                    let pending = i.q("prefix-arg");
                    let value = prefix.value(i);
                    i.store_internal_value(pending, value);
                }
                let unread = i.q("unread-command-events");
                let mut events = i.symbol_value(unread);
                for event in sequence.into_iter().rev() {
                    let event = if recorded {
                        Value::cons(Value::Sym(i.q("no-record")), event)
                    } else {
                        event
                    };
                    events = Value::cons(event, events);
                }
                i.store_internal_value(unread, events);
                return Ok(());
            }
            IsearchAction::QueryReplace(regexp) => {
                st.update_search_ring(i);
                st.clear(i);
                let command = Value::Sym(i.q(if regexp {
                    "isearch-query-replace-regexp"
                } else {
                    "isearch-query-replace"
                }));
                let arguments = st.prefix_argument.take()
                    .map(|prefix| vec![prefix.value(i)])
                    .unwrap_or_default();
                if let Err(flow) = st.with_lisp_state(i, |i| i.apply(&command, arguments)) {
                    report_flow(i, flow);
                }
                let mode_symbol = i.q("isearch-mode");
                if !i.symbol_value(mode_symbol).is_nil() {
                    let _ = i.set_symbol(mode_symbol, Value::Nil);
                    st.run_end_hook(i, false);
                }
                return Ok(());
            }
            IsearchAction::Occur(pattern) => {
                st.update_search_ring(i);
                st.clear(i);
                let mode_symbol = i.q("isearch-mode");
                let _ = i.set_symbol(mode_symbol, Value::Nil);
                st.run_end_hook(i, false);

                let depth = i.specbind_depth();
                let case_fold_search = i.q("case-fold-search");
                let search_upper_case = i.q("search-upper-case");
                let search_spaces_regexp = i.q("search-spaces-regexp");
                let spaces = search_spaces(i, st.lax_whitespace_enabled());
                let occur = Value::Sym(i.q("occur"));
                let result = i
                    .specbind(case_fold_search, st.case_fold.clone())
                    .and_then(|()| i.specbind(search_upper_case, Value::Nil))
                    .and_then(|()| i.specbind(search_spaces_regexp, spaces))
                    .and_then(|()| {
                        i.apply(&occur, vec![Value::string(pattern), Value::Nil])
                            .map(|_| ())
                    });
                if let Err(flow) = i.unbind_to(depth).and(result) {
                    report_flow(i, flow);
                }
                return Ok(());
            }
            IsearchAction::Highlight(pattern, lines) => {
                st.update_search_ring(i);
                st.clear(i);
                let mode_symbol = i.q("isearch-mode");
                let _ = i.set_symbol(mode_symbol, Value::Nil);
                st.run_end_hook(i, false);
                let spaces = search_spaces(i, st.lax_whitespace_enabled());
                run_isearch_highlight(i, pattern, st.case_fold.clone(), spaces, lines);
                return Ok(());
            }
        }
    };
    let destination = i.current_buffer;
    if i.buffers.get(search_buffer).is_some_and(|buffer| buffer.borrow().live) {
        i.set_current_buffer(search_buffer);
        st.clear(i);
        if destination != search_buffer {
            st.update_search_ring(i);
        }
        let mode_symbol = i.q("isearch-mode");
        let _ = i.set_symbol(mode_symbol, Value::Nil);
        st.run_end_hook(i, end_hook_quit);
    } else {
        st.clear(i);
    }
    if destination != search_buffer
        && i.buffers.get(destination).is_some_and(|buffer| buffer.borrow().live)
    {
        i.set_current_buffer(destination);
    }
    input_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod static_symbol_tests {
    use crate::lisp::{Interp, Value};

    #[test]
    fn regexp_quote_remains_the_bootstrapped_symbol_after_unintern() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let symbol = interp
                    .obarray
                    .intern_soft("regexp-quote")
                    .expect("regexp-quote is loaded during bootstrap");
                assert_eq!(interp.fixed_symbols.get("regexp-quote"), Some(&symbol));
                assert!(interp.fbound_p(symbol));
                assert!(interp.obarray.unintern_symbol(symbol));

                let function = Value::Sym(interp.q("regexp-quote"));
                let result = interp
                    .apply(&function, vec![Value::string("a.b")])
                    .expect("regexp-quote after unintern");
                assert!(matches!(result, Value::Str(_)));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
