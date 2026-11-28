use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write,
};

use crate::lisp::{Flow, Interp, Value, builtins::canonical_subr, value::Arity};

use super::{c_text, native_symbol_expression};

/// Emit native code from the Lisp compiler's final blocks.
/// An unsupported instruction leaves the function on the bytecode path.
pub(super) fn emit_body(
    i: &mut Interp,
    program: &Value,
    min_arity: u16,
    max_arity: u32,
) -> Result<Option<String>, Flow> {
    let Value::Vec(program) = program else {
        return Ok(None);
    };
    let program = program.borrow();
    let [arguments, blocks] = program.as_slice() else {
        return Ok(None);
    };
    let parameters = if arguments.is_nil() {
        String::new()
    } else {
        let lambda = i.parse_lambda(arguments, &[], None)?;
        let arity = if max_arity == u32::MAX {
            Arity::Many { min: min_arity }
        } else {
            Arity::Range {
                min: min_arity,
                max: max_arity as u16,
            }
        };
        let names = lambda
            .required
            .iter()
            .copied()
            .chain(lambda.optional.iter().map(|parameter| parameter.sym))
            .chain(lambda.rest);
        if lambda.bad_arglist
            || names
                .into_iter()
                .any(|symbol| i.obarray.symbol(symbol).uninterned)
            || lambda.arity() != arity
            || lambda
                .optional
                .iter()
                .any(|parameter| parameter.default.is_some() || parameter.supplied.is_some())
        {
            return Ok(None);
        }
        let mut parameters = String::from("unsigned long parameter_depth=A->binding_mark(E);\n");
        for (index, symbol) in lambda.required.iter().copied().enumerate() {
            let name = native_symbol_expression(i, symbol);
            writeln!(parameters, "BIND({name},args[{index}]);").unwrap();
        }
        for (index, parameter) in lambda.optional.iter().enumerate() {
            let index = lambda.required.len() + index;
            let name = native_symbol_expression(i, parameter.sym);
            writeln!(parameters, "BIND({name},n>{index}?args[{index}]:nil);").unwrap();
        }
        if let Some(rest) = lambda.rest {
            let index = lambda.required.len() + lambda.optional.len();
            let name = native_symbol_expression(i, rest);
            writeln!(
                parameters,
                "BIND({name},n>{index}?CHECK(LISTN(args+{index},n-{index})):nil);"
            )
            .unwrap();
        }
        parameters
    };
    Ok(emit_blocks(i, blocks, max_arity, &parameters))
}

fn emit_blocks(i: &Interp, blocks: &Value, max_arity: u32, parameters: &str) -> Option<String> {
    let mut by_label = HashMap::new();
    for (index, block) in blocks.list_to_vec().ok()?.into_iter().enumerate() {
        let Value::Vec(block) = block else {
            return None;
        };
        let block = block.borrow();
        let [label, body] = block.as_slice() else {
            return None;
        };
        if by_label
            .insert(i.sym_id(label)?, (index, body.clone()))
            .is_some()
        {
            return None;
        }
    }
    let entry = i.q_soft("entry")?;
    let mut pending = vec![entry];
    let mut emitted = HashSet::new();
    let mut locals = BTreeSet::new();
    let mut code = format!("goto B{};\n", by_label.get(&entry)?.0);
    while let Some(label) = pending.pop() {
        if !emitted.insert(label) {
            continue;
        }
        let (index, body) = by_label.get(&label)?;
        writeln!(code, "B{index}:").unwrap();
        let commands = body.list_to_vec().ok()?;
        let (tail, assignments) = commands.split_last()?;
        for command in assignments {
            let Value::Vec(command) = command else {
                return None;
            };
            match command.borrow().as_slice() {
                [op, destination, source] if symbol_named(i, op, "set") => {
                    let destination = local(destination, &mut locals)?;
                    let source = expression(i, source, &mut locals)?;
                    writeln!(code, "{destination}={source};").unwrap();
                }
                [op, value] if symbol_named(i, op, "effect") => {
                    let value = expression(i, value, &mut locals)?;
                    writeln!(code, "(void){value};").unwrap();
                }
                [op, destination, parameter] if symbol_named(i, op, "parameter") => {
                    let destination = local(destination, &mut locals)?;
                    let parameter = parameter
                        .int()
                        .and_then(|value| u32::try_from(value).ok())?;
                    if parameter >= max_arity {
                        return None;
                    }
                    writeln!(code, "{destination}=n>{parameter}?args[{parameter}]:nil;").unwrap();
                }
                _ => return None,
            }
        }
        let Value::Vec(tail) = tail else { return None };
        let mut target = |value: &Value| {
            let label = i.sym_id(value)?;
            let index = by_label.get(&label)?.0;
            pending.push(label);
            Some(index)
        };
        match tail.borrow().as_slice() {
            [op, value] if symbol_named(i, op, "return") => {
                let value = operand(value, &mut locals)?;
                if parameters.is_empty() {
                    writeln!(code, "return {value};").unwrap();
                } else {
                    writeln!(
                        code,
                        "{{em_obj result={value};UNBIND(parameter_depth);return result;}}"
                    )
                    .unwrap();
                }
            }
            [op, label] if symbol_named(i, op, "jump") => {
                let index = target(label)?;
                writeln!(code, "goto B{index};").unwrap();
            }
            [op, left, right, equal, unequal] if symbol_named(i, op, "cond-jump") => {
                let value = if nil_literal(left) {
                    operand(right, &mut locals)?
                } else if nil_literal(right) {
                    operand(left, &mut locals)?
                } else {
                    return None;
                };
                let equal = target(equal)?;
                let unequal = target(unequal)?;
                writeln!(code, "if(TRUTH({value}))goto B{unequal};goto B{equal};").unwrap();
            }
            _ => return None,
        }
    }
    // Constant propagation can leave a parameter or slot unused in the emitted C.
    let mut body = String::from("const em_obj nil=NIL;\n(void)nil;(void)args;(void)n;\n");
    for slot in locals {
        writeln!(body, "em_obj local{slot}=nil;(void)local{slot};").unwrap();
    }
    body.push_str(parameters);
    body.push_str(&code);
    Some(body)
}

fn symbol_named(i: &Interp, symbol: &Value, name: &str) -> bool {
    i.sym_id(symbol)
        .is_some_and(|symbol| Some(symbol) == i.q_soft(name))
}

fn local(value: &Value, names: &mut BTreeSet<usize>) -> Option<String> {
    let slot = value.int().and_then(|value| usize::try_from(value).ok())?;
    names.insert(slot);
    Some(format!("local{slot}"))
}

fn nil_literal(value: &Value) -> bool {
    matches!(value, Value::Str(text) if *text.borrow() == "nil")
}

fn operand(value: &Value, names: &mut BTreeSet<usize>) -> Option<String> {
    match value {
        Value::Str(_) if nil_literal(value) => Some("nil".to_owned()),
        Value::Str(text) => Some(format!("KDC({})", c_text(&text.borrow()))),
        _ => local(value, names),
    }
}

fn expression(i: &Interp, value: &Value, names: &mut BTreeSet<usize>) -> Option<String> {
    let Value::Vec(call) = value else {
        return operand(value, names);
    };
    let call = call.borrow();
    let [op, Value::Str(name), arguments] = call.as_slice() else {
        return None;
    };
    if !symbol_named(i, op, "primitive-call") {
        return None;
    }
    let name = name.borrow();
    let subr = canonical_subr(&name.to_unicode_lossy())?;
    if subr.arity == Arity::Unevalled {
        return None;
    }
    let arguments = arguments
        .list_to_vec()
        .ok()?
        .iter()
        .map(|value| operand(value, names))
        .collect::<Option<Vec<_>>>()?;
    let argv = if arguments.is_empty() {
        "0".to_owned()
    } else {
        format!("((em_obj[]){{{}}})", arguments.join(","))
    };
    Some(format!(
        "CALL_BUILTIN({},{argv},{})",
        c_text(&name),
        arguments.len(),
    ))
}
