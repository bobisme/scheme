use scheme::{Engine, Value};

#[test]
fn composite_accessors_follow_each_path_in_a_tree() -> scheme::Result<()> {
    fn tree(depth: usize, position: usize) -> String {
        if depth == 0 {
            position.to_string()
        } else {
            format!(
                "(cons {} {})",
                tree(depth - 1, position * 2),
                tree(depth - 1, position * 2 + 1)
            )
        }
    }

    let mut vm = Engine::new();
    vm.eval("(import (prefix (scheme cxr) paths:))")?;
    for depth in [3, 4] {
        vm.eval(&format!("(define tree {})", tree(depth, 0)))?;
        for position in 0..1 << depth {
            let path: String = (0..depth)
                .map(|shift| {
                    if position & (1 << shift) == 0 {
                        'a'
                    } else {
                        'd'
                    }
                })
                .collect();
            let result = vm.eval(&format!("(paths:c{path}r tree)"))?;
            assert_eq!(result, Value::Integer(position), "path c{path}r");
        }
    }
    assert!(vm.eval("(import (only (scheme base) cddddr))").is_err());
    assert!(vm.eval("(import (only (scheme cxr) caar))").is_err());
    Ok(())
}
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
#[test]
fn host_resolution_is_lazy_named_and_caches_the_loaded_library() -> scheme::Result<()> {
    use scheme::{LibraryNamePart, SourceRequest};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let mut engine = scheme::Engine::new();
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&requests);
    engine.set_source_resolver(move |request| {
        observed.fetch_add(1, Ordering::Relaxed);
        Ok(match request {
            SourceRequest::Library(
                [
                    LibraryNamePart::Identifier(name),
                    LibraryNamePart::Integer(1),
                ],
            ) if name == "assets" => Some(
                "(define-library (assets 1)
                       (import (scheme base)) (export value)
                       (begin (define value 42)))"
                    .to_owned(),
            ),
            _ => None,
        })
    });
    assert!(engine.eval("(import (scheme file))").is_err());
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    let source = "(import (assets 1)) value";
    assert_eq!(engine.eval(source)?, scheme::Value::Integer(42));
    assert_eq!(engine.eval(source)?, scheme::Value::Integer(42));
    assert_eq!(requests.load(Ordering::Relaxed), 1);

    let mut isolated = scheme::Engine::new();
    assert!(isolated.eval(source).is_err());
    isolated
        .set_source_resolver(|_| Ok(Some("(define-library (wrong name) (begin #f))".to_owned())));
    assert!(isolated.eval(source).is_err());
    isolated.set_source_resolver(|_| Ok(None));
    assert!(isolated.eval("(import (wrong name))").is_err());
    Ok(())
}

#[test]
fn includes_and_cond_expand_use_supplied_sources_without_loading_unselected_code()
-> scheme::Result<()> {
    use scheme::{LibraryNamePart, SourceRequest};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let mut vm = Engine::new();
    vm.register_include_source("definitions", "(DEFINE ANSWER 40)");
    let include_requests = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&include_requests);
    vm.set_source_resolver(move |request| {
        Ok(match request {
            SourceRequest::Library([LibraryNamePart::Identifier(name)]) if name == "dormant" => {
                Some(
                    "(define-library (dormant)
                       (import (scheme base))
                       (begin (error \"initialized during feature detection\")))"
                        .to_owned(),
                )
            }
            SourceRequest::Include {
                library: Some([LibraryNamePart::Identifier(name)]),
                name: "declarations",
            } if name == "answer" => {
                observed.fetch_add(1, Ordering::Relaxed);
                Some(
                    "(import (scheme base))
                     (export answer)
                     (include-ci \"definitions\")"
                        .to_owned(),
                )
            }
            _ => None,
        })
    });
    let result = vm.eval(
        r#"(define-library (answer)
              (cond-expand
                ((and r7rs (library (dormant)) (not (library (scheme file))))
                 (include-library-declarations "declarations"))
                (else (include "unavailable"))))
            (import (answer))
            (let ()
              (cond-expand ((or (library (scheme file)) r7rs)
                            (define extra 2)))
              (list (+ answer extra) (features)))"#,
    )?;
    assert_eq!(vm.write(result)?, "(42 (r7rs))");
    assert_eq!(include_requests.load(Ordering::Relaxed), 1);
    assert!(vm.eval("(import (dormant))").is_err());
    Ok(())
}

#[test]
fn program_includes_respect_lexical_bindings_and_bound_recursive_expansion() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.register_include_source("top", "(define global-value 40)");
    vm.register_include_source("local", "(define local-value (+ global-value 2))");
    let result = vm.eval(
        r#"(include "top")
            (let ()
              (include "local")
              local-value)"#,
    )?;
    assert_eq!(result, Value::Integer(42));
    assert_eq!(
        vm.eval(r#"(let ((include (lambda (name) 17))) (include "unavailable"))"#)?,
        Value::Integer(17)
    );
    let error = vm.eval(r#"(include "Cargo.toml")"#).unwrap_err();
    assert!(error.to_string().contains("unknown include source"));
    assert!(vm.eval("(cond-expand (else 1) (r7rs 2))").is_err());
    assert_eq!(
        vm.eval(
            "(define-syntax if-r7rs
                   (syntax-rules () ((_) (cond-expand (r7rs 42) (else 0)))))
                 (if-r7rs)"
        )?,
        Value::Integer(42)
    );
    vm.register_include_source("cycle", r#"(include "cycle")"#);
    assert!(
        vm.eval(r#"(include "cycle")"#)
            .unwrap_err()
            .to_string()
            .contains("expansion limit")
    );
    Ok(())
}
