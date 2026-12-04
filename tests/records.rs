use scheme::{Engine, Value};

#[test]
fn record_exports_initialize_fields_in_constructor_order() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval(
        "(define-library (test accounts)
           (import (prefix (only (scheme base) define-record-type) core:))
           (export account-type make-account account? label balance set-balance! notes)
           (begin
             (core:define-record-type account-type
               (make-account balance label)
               account?
               (label label)
               (balance balance set-balance!)
               (notes notes))))
         (import (prefix (test accounts) acct:))
         (define a (acct:make-account 4 'checking))",
    )?;
    let value = vm.eval(
        "(list (acct:account? a) (acct:account? '#(checking 4)) (vector? a)
               (acct:label a) (acct:balance a) (eqv? a a)
               (eqv? a (acct:make-account 4 'checking)))",
    )?;
    assert_eq!(vm.write(value)?, "(#t #f #f checking 4 #t #f)");
    assert_eq!(vm.eval("(acct:notes a)")?, Value::Unspecified);
    assert_eq!(vm.eval("(acct:set-balance! a 42)")?, Value::Unspecified);
    assert_eq!(vm.eval("(acct:balance a)")?, Value::Integer(42));
    let kind = vm.eval("acct:account-type")?;
    let account = vm.eval("a")?;
    assert_eq!(vm.write(kind)?, "#<record-type>");
    assert_eq!(vm.write(account)?, "#<record>");
    Ok(())
}

#[test]
fn macro_generated_internal_record_types_are_generative() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let value = vm.eval(
        "(define-syntax install
           (syntax-rules ()
             ((_ type make check get put)
              (begin (define-record-type type (make x) check (x get put))))))
         (define (factory)
           (define (build x) (make x))
           (install type make check get put)
           (set! type #f)
           (list build check get put))
         (define a (factory))
         (define b (factory))
         (define old ((car a) 9))
         (define new ((car b) 9))
         (list ((cadr a) old) ((cadr b) new) ((cadr a) new) ((cadr b) old)
               ((caddr a) old) ((caddr b) new))",
    )?;
    assert_eq!(vm.write(value)?, "(#t #t #f #f 9 9)");
    assert!(vm.eval("((caddr a) new)").is_err());
    assert!(vm.eval("((cadddr a) new 0)").is_err());
    assert!(vm.eval("((cadddr a) '#(9) 0)").is_err());
    assert_eq!(vm.eval("((caddr b) new)")?, Value::Integer(9));
    Ok(())
}

#[test]
fn records_trace_their_type_and_cyclic_fields_in_the_heap() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let value = vm.eval(
        "(define-record-type <node> (node payload) node? (payload payload set-payload!))
         (define read-cycle
           (let ((get payload))
             (lambda (n) (let ((p (get n))) (and (eq? (cdr p) n) ((car p)))))))
         (let ((n (node #f)) (x 18))
           (set-payload! n (cons (lambda () x) n))
           n)",
    )?;
    let read = vm.procedure("read-cycle")?;
    vm.eval(
        "(set! read-cycle #f) (set! <node> #f) (set! node #f)
             (set! node? #f) (set! payload #f) (set! set-payload! #f)",
    )?;
    vm.collect(&[value], &[read]);
    assert_eq!(vm.call(read, &[value])?, Value::Integer(18));
    vm.collect(&[], &[read]);
    assert!(vm.call(read, &[value]).is_err());
    Ok(())
}

#[test]
fn record_mutation_preserves_escaped_packed_arguments() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval(
        "(define-record-type <slot> (make-slot value) slot? (value contents set-contents!))
         (define saved (make-slot '()))
         (define (run n items) (set-contents! saved items) n)",
    )?;
    let run = vm.procedure("run")?;
    assert_eq!(vm.call_i32_list(run, 23, &[1, 3, 5])?, 23);
    vm.collect(&[], &[run]);
    let value = vm.eval("(contents saved)")?;
    assert_eq!(vm.write(value)?, "(1 3 5)");
    Ok(())
}

#[test]
fn empty_records_work_and_bad_record_definitions_are_rejected() -> scheme::Result<()> {
    let mut vm = Engine::new();
    assert_eq!(
        vm.eval("(define-record-type <empty> (empty) empty?) (empty? (empty))")?,
        Value::Boolean(true)
    );
    assert!(vm.eval("(empty 1)").is_err());
    for source in [
        "(define-record-type <x> (make missing) x?)",
        "(define-record-type <x> (make x x) x? (x get))",
        "(define-record-type <x> (make x) x? (x get) (x other))",
        "(define-record-type <x> (make x) get (x get))",
        "(define-record-type <x> (make x) x? (x get set! extra))",
        "(let () 1 (define-record-type <x> (make) x?) 2)",
    ] {
        assert!(vm.eval(source).is_err(), "{source}");
    }
    Ok(())
}
