//! Emit a native unit from the program compiled by the Lisp frontend.
//! Bootstrap compilation also takes its companion .elc from this invocation.

use std::fmt::Write;

use super::{
    BYTECODE_ONLY_UNIT, C_PRELUDE, LATE_INIT, NativeOptions, c_name, c_text, compile_source_to,
    emit_fn_descriptor, file_init, limple,
};
use crate::lisp::text::{EmacsStr, EmacsText};
use crate::lisp::{Flow, Interp, Value};

pub(super) fn requested(i: &Interp) -> bool {
    let enabled = |name| {
        i.q_soft(name)
            .is_some_and(|variable| i.bound_p(variable) && i.symbol_value(variable).truthy())
    };
    (enabled("comp-running-batch-compilation") && enabled("byte+native-compile"))
        || enabled("comp-post-pass-hooks")
        || enabled("comp-disabled-passes")
}

pub(super) fn has_context(i: &Interp) -> bool {
    i.q_soft("comp-ctxt")
        .is_some_and(|variable| matches!(i.symbol_value(variable), Value::Record(_)))
}

pub(super) fn compile_context(i: &mut Interp, output: &EmacsStr) -> Result<(), Flow> {
    let (function, _) = i.read_from_string(
        r#"(lambda ()
             (let ((print-circle t)
                   (print-gensym t)
                   (print-level nil)
                   (print-length nil)
                   (print-escape-newlines t))
               (cl-labels
                   ((literal (value)
                      (when (or (numberp value) (stringp value)
                                (and (symbolp value)
                                     (eq value (intern-soft (symbol-name value)))))
                        (prin1-to-string value)))
                    (slot (value)
                      (and (comp-mvar-p value)
                           (natnump (comp-mvar-slot value))
                           (comp-mvar-slot value)))
                    (operand (value)
                      (when (comp-mvar-p value)
                        (if (and (comp-cstr-imm-vld-p value)
                                 (not (gethash (comp-cstr-imm value)
                                               (comp-ctxt-non-materializable-objs-h comp-ctxt))))
                            (literal (comp-cstr-imm value))
                          (slot value))))
                    (expression (value)
                      (pcase value
                        (`(,(or 'call 'callref) ,(and name (pred symbolp)) . ,arguments)
                         (vector 'primitive-call (symbol-name name) (mapcar #'operand arguments)))
                        (_ (operand value))))
                    (instruction (insn)
                      (pcase insn
                        ((or (pred null) `(comment . ,_) `(assume . ,_) `(phi . ,_)) 'ignore)
                        (`(setimm ,destination ,value)
                         (vector 'set (slot destination) (literal value)))
                        (`(set ,destination ,value)
                         (vector 'set (slot destination) (expression value)))
                        (`(,(or 'call 'callref) . ,_)
                         (vector 'effect (expression insn)))
                        (`(set-par-to-local ,destination ,index)
                         (vector 'parameter (slot destination) index))
                        (`(return ,value) (vector 'return (operand value)))
                        (`(jump ,target) (vector 'jump target))
                        (`(cond-jump ,left ,right ,equal ,unequal)
                         (vector 'cond-jump (operand left) (operand right) equal unequal))))
                    (blocks (name byte)
                      (let ((function (gethash name (comp-ctxt-funcs-h comp-ctxt))))
                        (when (and (or (comp-func-d-p function)
                                       (and (comp-func-l-p function)
                                            (comp-args-p (comp-func-l-args function))))
                                   ;; An instantiated closure has its own bytecode
                                   ;; constants. Its LIMPLE prototype lacks them.
                                   (eq (comp-func-byte-func function) byte))
                          (let (result)
                            (maphash (lambda (label block)
                                       (push (vector label (delq 'ignore
                                                                  (mapcar #'instruction (comp-block-insns block))))
                                             result))
                                     (comp-func-blocks function))
                            (vector (and (comp-func-d-p function)
                                         (comp-func-d-lambda-list function))
                                    result))))))
                 (cons
                  (vector (comp-ctxt-speed comp-ctxt)
                        (comp-ctxt-debug comp-ctxt)
                        (comp-ctxt-compiler-options comp-ctxt)
                        (comp-ctxt-driver-options comp-ctxt)
                        (comp-ctxt-with-late-load comp-ctxt))
                (mapcar
                 (lambda (form)
                   (if (byte-to-native-func-def-p form)
                       (let* ((fn (byte-to-native-func-def-byte-func form))
                              (arity (func-arity fn))
                              (interactive (interactive-form fn)))
                         (vector (byte-to-native-func-def-name form)
                                 (car arity) (cdr arity)
                                 (or (documentation fn t) "")
                                 (prin1-to-string (help-function-arglist fn t))
                                 (prin1-to-string
                                  (and interactive (append interactive (command-modes fn))))
                                 (prin1-to-string fn)
                                 (blocks (byte-to-native-func-def-c-name form) fn)))
                     (prin1-to-string
                      (list 'eval (list 'quote (byte-to-native-top-level-form form))
                            (byte-to-native-top-level-lexical form)))))
                 (comp-ctxt-top-level-forms comp-ctxt))))))"#,
        0,
    )?;
    let function = i.eval(&function)?;
    let program = i.apply(&function, Vec::new())?;
    let Value::Cons(program) = program else {
        return Err(i.error("Invalid native compilation program"));
    };
    let options = crate::lisp::eval::cons_car(i, &program)?;
    let Value::Vec(options) = options else {
        return Err(i.error("Invalid native compilation context settings"));
    };
    let (options, with_late_load) = {
        let settings = options.borrow();
        let Some((with_late_load, options)) = settings.split_last() else {
            return Err(i.error("Invalid native compilation context settings"));
        };
        (NativeOptions::from_values(i, options)?, with_late_load.truthy())
    };
    let forms = crate::lisp::eval::cons_cdr(i, &program)?;

    let mut code = String::from(C_PRELUDE);
    let mut init = file_init(false);
    let mut late_init = with_late_load.then(|| String::from(LATE_INIT));
    let mut has_native_functions = false;
    for (index, form) in i.proper_list_to_vec(&forms)?.into_iter().enumerate() {
        match form {
            Value::Str(form) => {
                let literal = c_text(&form.borrow());
                write!(
                    init,
                    "{{em_obj f=A->read(E,{literal},sizeof({literal})-1);\
                      if(!f||!A->eval(E,f))return 1;}}"
                )
                .unwrap();
            }
            Value::Vec(function) => {
                has_native_functions = true;
                emit_function(
                    i,
                    &mut code,
                    &mut init,
                    late_init.as_mut(),
                    index,
                    &function.borrow(),
                )?;
            }
            _ => return Err(i.error("Invalid native compilation form")),
        }
    }
    if options.speed < 0 && !has_native_functions {
        code.push_str(BYTECODE_ONLY_UNIT);
    }
    init.push_str("return 0;}\n");
    code.push_str(&init);
    if let Some(late_init) = late_init {
        code.push_str(&late_init);
        code.push_str("return 0;}\n");
    }
    compile_source_to(i, &code, output, &options)
}

fn emit_function(
    i: &mut Interp,
    code: &mut String,
    init: &mut String,
    late_init: Option<&mut String>,
    index: usize,
    function: &[Value],
) -> Result<(), Flow> {
    let [name, min, max, Value::Str(doc), Value::Str(args), Value::Str(interactive), Value::Str(body), blocks] =
        function
    else {
        return Err(i.error("Invalid native compilation function"));
    };
    let name = i
        .sym_id(name)
        .ok_or_else(|| i.wrong_type_mut("symbolp", name))?;
    let min = min
        .int()
        .and_then(|value| u16::try_from(value).ok())
        .ok_or_else(|| i.error("Invalid native compilation function arity"))?;
    let max = if matches!(max, Value::Sym(id) if *id == i.q("many")) {
        u32::MAX
    } else {
        max.int()
            .and_then(|value| u16::try_from(value).ok())
            .map(u32::from)
            .ok_or_else(|| i.error("Invalid native compilation function arity"))?
    };
    let name = i.symbol_name_text(name);
    let cn = c_name(&name, index);
    let body = limple::emit_body(i, blocks, min, max)?.unwrap_or_else(|| {
        // Spilled bytecode handles functions with instructions the native emitter
        // has not implemented, including lexical closures and nonlocal exits.
        let literal = c_text(&body.borrow());
        format!("return (A->call_lambda)(E,KDC({literal}),args,n);")
    });
    write!(
        code,
        "static em_obj {cn}(const void *A_,em_env E,const em_obj *args,long n){{\
           A_t A=(A_t)A_;{body}}}"
    )
    .unwrap();
    code.push_str(&emit_fn_descriptor(
        &name,
        &cn,
        (u32::from(min), max),
        &doc.borrow(),
        &args.borrow(),
        &interactive.borrow(),
        &EmacsText::new(),
    ));
    let registration = format!("if(A->defsubr(A,E,U,&D{cn}))return 1;");
    init.push_str(&registration);
    if let Some(late) = late_init {
        late.push_str(&registration);
    }
    Ok(())
}
