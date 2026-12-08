//! Process coding selection and conversion state.
use super::*;

#[derive(Default)]
pub(super) struct State {
    pub output: super::super::builtins::coding_stream::Decoder,
    pub error: super::super::builtins::coding_stream::Decoder,
    pub input: super::super::builtins::coding_stream::Encoder,
    pub stderr_name: String,
}

fn variable(i: &mut Interp, name: &str) -> Value {
    // These names are native references to fixed Lisp variables. Keep the
    // original cells if Lisp removes their public names from the obarray.
    let id = i.q(name);
    i.symbol_value(id)
}

fn pair(value: Value) -> (Value, Value) {
    match value {
        Value::Cons(pair) => {
            let pair = pair.borrow();
            (pair.car.clone(), pair.cdr.clone())
        }
        value => (value.clone(), value),
    }
}

pub(super) fn name(i: &mut Interp, coding: &Value) -> Result<String, Flow> {
    if coding.is_nil() {
        return Ok("nil".into());
    }
    super::super::builtins::misc::check_coding(i, coding)
}

/// An explicit scalar sets both directions. A pipe process preserves nil
/// members of an explicit pair; other processes fill them from defaults.
pub(super) fn constructor(
    i: &mut Interp,
    args: &Value,
    pipe: bool,
) -> Result<(String, String), Flow> {
    constructor_with_rule(i, args, pipe, Value::Nil)
}

pub(super) fn child(i: &mut Interp, args: &Value, command: &[Value]) -> Result<(String, String), Flow> {
    let explicit = kw(i, args, ":coding");
    let (read, write) = pair(explicit);
    let needs_rule = (read.is_nil() && variable(i, "coding-system-for-read").is_nil())
        || (write.is_nil() && variable(i, "coding-system-for-write").is_nil());
    let rule = if command.is_empty() || !needs_rule {
        Value::Nil
    } else {
        let mut parameters = vec![
            Value::Sym(i.q("start-process")),
            kw(i, args, ":name"),
            kw(i, args, ":buffer"),
        ];
        parameters.extend_from_slice(command);
        super::super::builtins::call_canonical_builtin(i, "find-operation-coding-system", parameters)?
    };
    constructor_with_rule(i, args, false, rule)
}

fn constructor_with_rule(
    i: &mut Interp,
    args: &Value,
    pipe: bool,
    rule: Value,
) -> Result<(String, String), Flow> {
    let explicit = kw(i, args, ":coding");
    let mut defaults = || -> Result<(Value, Value), Flow> {
        let value = variable(i, "default-process-coding-system");
        if !matches!(value, Value::Cons(_) | Value::Nil) {
            return Err(i.wrong_type_mut("listp", &value));
        }
        let (read, write) = pair(value);
        let (rule_read, rule_write) = pair(rule.clone());
        let override_read = variable(i, "coding-system-for-read");
        let override_write = variable(i, "coding-system-for-write");
        Ok((
            if override_read.is_nil() {
                if rule_read.is_nil() { read } else { rule_read }
            } else {
                override_read
            },
            if override_write.is_nil() {
                if rule_write.is_nil() { write } else { rule_write }
            } else {
                override_write
            },
        ))
    };
    let (mut read, mut write) = if explicit.is_nil() {
        defaults()?
    } else {
        pair(explicit.clone())
    };
    if !pipe && !explicit.is_nil() && (read.is_nil() || write.is_nil()) {
        let (default_read, default_write) = defaults()?;
        if read.is_nil() {
            read = default_read;
        }
        if write.is_nil() {
            write = default_write;
        }
    }
    // Validate both before changing any process state or creating OS I/O.
    Ok((name(i, &read)?, name(i, &write)?))
}

pub(super) fn encoding_name(i: &mut Interp, coding: &Value) -> Result<String, Flow> {
    name(i, coding)?;
    let resolved = super::super::builtins::misc::coding_inherit_file_eol(i, coding, &Value::Nil)?;
    name(i, &resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp::obarray::Obarray;

    #[test]
    fn native_coding_variables_keep_their_original_cells_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();

        for name in [
            "default-process-coding-system",
            "coding-system-for-read",
            "coding-system-for-write",
        ] {
            let original = interp.q(name);
            interp.obarray.symbol_mut(original).value = Value::Int(17);
            assert!(interp.obarray.unintern_symbol(original));

            let replacement = interp.intern(name);
            interp.obarray.symbol_mut(replacement).value = Value::Int(23);

            assert_ne!(original, replacement);
            assert!(
                matches!(variable(&mut interp, name), Value::Int(17)),
                "{name} resolved to the replacement cell"
            );
        }
    }
}
