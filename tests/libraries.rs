use scheme::{Engine, Value};

#[test]
fn local_transformers_resolve_peers_and_literals_by_binding() -> scheme::Result<()> {
    let mut engine = Engine::new();
    let result = engine.eval(
        "(let-syntax ((select (syntax-rules () ((_) 'outer))))
           (list
             (let-syntax ((select (syntax-rules () ((_) 'inner)))
                          (peer (syntax-rules () ((_) (select)))))
               (list (select) (peer)))
             (letrec-syntax ((select (syntax-rules () ((_) 'inner)))
                             (peer (syntax-rules (select)
                                     ((_ select) (select))
                                     ((_ other) 'shadowed))))
               (list (peer select) (let ((select 0)) (peer select))))
             (let ((key 40))
               (let-syntax ((choose (syntax-rules (key)
                                      ((_ key) key)
                                      ((_ other) -1)))
                            (add! (syntax-rules ()
                                    ((_ value) (set! key (+ key value))))))
                 ((lambda () (let ((key 0)) (add! 2))))
                 (list (choose key) (let ((key 0)) (choose key)))))))",
    )?;
    assert_eq!(
        engine.write(result)?,
        "((inner outer) (inner shadowed) (42 -1))"
    );
    Ok(())
}

#[test]
fn generated_transformers_keep_binders_fresh_and_expand_internal_definitions() -> scheme::Result<()>
{
    let mut engine = Engine::new();
    let result = engine.eval(
        "(define-syntax make
           (syntax-rules ()
             ((_ k)
              (let ((tmp 1))
                (let-syntax ((k (syntax-rules ()
                                  ((_ expr) (let ((tmp 2)) expr)))))
                  (k tmp))))))
         (list (make get)
           (let ()
             (define-syntax setup
               (syntax-rules ()
                 ((_ name)
                  (begin (define (name) (read-later))
                         (define (helper) later)
                         (define-syntax read-later (syntax-rules () ((_) (helper))))))))
             (setup get)
             (define later 42)
             (get)))",
    )?;
    assert_eq!(engine.write(result)?, "(1 42)");
    assert!(engine.eval("(let ((x 1)) x (define x 2) x)").is_err());
    let error = engine
        .eval("(letrec-syntax ((spin (syntax-rules () ((_) (begin (spin)))))) (spin))")
        .unwrap_err();
    assert!(error.to_string().contains("macro expansion limit"));
    Ok(())
}

#[test]
fn exported_macros_keep_private_bindings_and_recognize_import_aliases() -> scheme::Result<()> {
    let mut engine = Engine::new();
    engine.eval(
        "(define-library (test origin)
           (import (scheme base))
           (export state increment tag choose)
           (begin
             (define state 10)
             (define tag 0)
             (define (increment n) (set! state (+ state n)) state)
             (define-syntax get-state (syntax-rules () ((_) state)))
             (define-syntax choose
               (syntax-rules (tag)
                 ((_ tag value) (let ((tmp value)) (+ tmp (get-state))))
                 ((_ other value) -1)))))

         (define-library (test facade)
           (import (scheme base)
                   (rename (test origin) (tag marker) (state shared)))
           (export marker shared choose increment))

         (import (prefix (test facade) lib:))
         (define state 900)
         (define tag 0)
         (define (+ a b) 500)",
    )?;

    assert_eq!(engine.eval("(lib:increment 2)")?, Value::Integer(12));
    engine.collect(&[], &[]);
    assert_eq!(engine.eval("lib:shared")?, Value::Integer(12));
    assert_eq!(
        engine.eval("(let ((state 800) (tmp 4)) (lib:choose lib:marker tmp))")?,
        Value::Integer(16)
    );
    assert_eq!(engine.eval("(lib:choose tag 4)")?, Value::Integer(-1));
    assert_eq!(
        engine.eval("(let ((lib:marker 0)) (lib:choose lib:marker 4))")?,
        Value::Integer(-1)
    );
    assert!(engine.eval("(get-state)").is_err());
    assert!(engine.eval("(set! lib:shared 7)").is_err());
    Ok(())
}

#[test]
fn import_sets_keep_primitive_and_syntax_bindings() -> scheme::Result<()> {
    let mut engine = Engine::new();
    let result = engine.eval(
        "(define-library (test operations 1)
           (import (prefix (only (scheme base) define define-syntax syntax-rules + -) core:))
           (export answer (rename core:+ plus) (rename core:- minus))
           (begin
             (core:define-syntax build
               (core:syntax-rules () ((_ x) (core:+ x 2))))
             (core:define (answer) (build (next)))
             (core:define (next) 40)))
         (import (rename (except (test operations 1) minus) (plus sum)))
         (sum (answer) 0)",
    )?;
    assert_eq!(result, Value::Integer(42));
    assert!(engine.eval("(minus 1 1)").is_err());
    assert!(
        engine
            .eval("(import (only (test operations 1) missing))")
            .is_err()
    );
    assert_eq!(engine.eval("(sum (answer) 0)")?, Value::Integer(42));
    Ok(())
}

#[test]
fn failed_imports_leave_top_level_bindings_and_preserve_initializer_effects() -> scheme::Result<()>
{
    let mut engine = Engine::new();
    engine.eval(
        "(define-library (test state)
           (import (scheme base))
           (export counter step)
           (begin
             (define counter 0)
             (define (step) (set! counter (+ counter 1)))))
         (define-library (test failing)
           (import (scheme base) (test state))
           (begin (step) (error \"failed\")))
         (define-library (test waiter) (import (test postponed)) (export value))
         (import (test state))",
    )?;
    assert!(engine.eval("(import (test waiter))").is_err());
    assert_eq!(
        engine.eval(
            "(define-library (test postponed)
           (import (scheme base)) (export value) (begin (define value 42)))
         (import (test waiter)) value",
        )?,
        Value::Integer(42)
    );

    assert!(engine.eval("(import (test failing))").is_err());
    assert!(engine.eval("(import (test failing))").is_err());
    assert_eq!(engine.eval("counter")?, Value::Integer(1));
    assert!(
        engine
            .eval("(import (rename (test postponed) (value counter)))")
            .is_err()
    );
    assert_eq!(engine.eval("counter")?, Value::Integer(1));
    assert!(engine.eval("(define counter 9)").is_err());

    engine.eval(
        "(define-library (test a) (import (test b)))
                 (define-library (test b) (import (test a)))",
    )?;
    let error = engine.eval("(import (test a))").unwrap_err();
    assert!(error.to_string().contains("cyclic library import"));
    Ok(())
}

#[test]
fn library_initializers_share_the_evaluation_instruction_limit() -> scheme::Result<()> {
    let source = |name, value| {
        format!(
            "(define-library (fuel {name})
           (import (scheme base)) (export {name})
           (begin {} (define {name} {value})))",
            "0 ".repeat(32)
        )
    };
    let setup = format!("{} {}", source("one", 1), source("two", 2));
    let mut engine = Engine::new();
    engine.eval(&setup)?;
    engine.set_instruction_limit(Some(50));
    let error = engine.eval("(import (fuel one) (fuel two))").unwrap_err();
    assert!(error.to_string().contains("instruction limit exceeded"));

    let mut engine = Engine::new();
    engine.eval(&setup)?;
    engine.set_instruction_limit(Some(50));
    assert_eq!(engine.eval("(import (fuel one)) one")?, Value::Integer(1));
    assert_eq!(engine.eval("(import (fuel two)) two")?, Value::Integer(2));
    Ok(())
}
