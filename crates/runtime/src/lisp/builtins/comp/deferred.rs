//! Record bytecode definitions and dispatch their late compilation at idle.

use super::{cache::source_for_bytecode, compiler_available};
use crate::lisp::{
    Flow, Interp, Value,
    builtins::hashfn::{f_puthash, gethash_entry},
};

pub(crate) fn maybe_defer_native_compilation(
    i: &mut Interp,
    name: &Value,
    definition: &Value,
) -> Result<(), Flow> {
    if i.noninteractive || i.boot_loading || !i.reading_elc {
        return Ok(());
    }
    let Value::Lambda(function) = definition else {
        return Ok(());
    };
    if function.is_macro {
        return Ok(());
    }

    let jit = i.q("native-comp-jit-compilation");
    let no_spawn = i.q("comp-no-spawn");
    let purify = i.q("purify-flag");
    if !i.symbol_value(jit).truthy()
        || i.symbol_value(no_spawn).truthy()
        || (i.bound_p(purify) && i.symbol_value(purify).truthy())
    {
        return Ok(());
    }
    let filename = i.q("load-true-file-name");
    let filename = i.symbol_value(filename);
    let Value::Str(path) = &filename else {
        return Ok(());
    };
    if !path.borrow().ends_with(".elc") {
        return Ok(());
    }
    if !function
        .try_is_bytecode()
        .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
    {
        return Ok(());
    }
    for table in ["comp-no-native-file-h", "comp--no-native-compile"] {
        let table = i.q(table);
        if gethash_entry(i, &filename, &i.symbol_value(table))?.is_some_and(|value| value.truthy()) {
            return Ok(());
        }
    }
    let Some(source) = source_for_bytecode(i, &path.borrow())? else {
        return Ok(());
    };
    if !compiler_available() {
        return Ok(());
    }

    // Save the actual object from defalias, before after-load hooks can
    // replace it. The late initializer only replaces matching definitions.
    let pending = i.q("comp-deferred-pending-h");
    f_puthash(
        i,
        vec![name.clone(), definition.clone(), i.symbol_value(pending)].into(),
    )?;
    // Record each request and let comp-run coalesce jobs when the next
    // timer check delivers them.
    i.deferred_native_sources.push(source);
    Ok(())
}

pub(crate) fn run_deferred_compilations(i: &mut Interp) -> Result<bool, Flow> {
    if i.deferred_native_sources.is_empty() {
        return Ok(false);
    }
    // Loading comp-run can itself service events. Leave this batch out of
    // reach of nested timer checks until its scheduler has been initialized.
    let mut sources = std::mem::take(&mut i.deferred_native_sources);
    let scheduler = Value::Sym(i.q("native--compile-async"));
    let late = Value::Sym(i.q("late"));
    while let Some(source) = sources.pop() {
        let depth = i.case_handlers.len();
        i.case_handlers
            .push(crate::lisp::error::CaseHandler::single(Value::t()));
        let result = i.apply(&scheduler, vec![Value::string(&source), Value::Nil, late.clone()]);
        let result = i.offer_flow(result);
        i.case_handlers.truncate(depth);
        match result {
            Ok(_) => {}
            Err(Flow::Signal(signal)) if signal.claims_frame(depth) => {
                i.finish_quit_unwind();
                let error = i.prin1_to_string(&signal.condition);
                i.message(&format!("Error scheduling native compilation of {source}: {error}"));
            }
            Err(flow) => {
                sources.append(&mut i.deferred_native_sources);
                i.deferred_native_sources = sources;
                return Err(flow);
            }
        }
    }
    Ok(true)
}
