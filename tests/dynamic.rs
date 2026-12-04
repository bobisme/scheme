use scheme::{Engine, Value};

fn printed(vm: &mut Engine, source: &str) -> String {
    let value = vm.eval(source).unwrap();
    vm.write(value).unwrap()
}

#[test]
fn guard_selects_clauses_after_winding_out_and_delegates_at_the_raise_site() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
        (define p (make-parameter 'outside))
        (define path '())
        (define (log label) (set! path (cons (list label (p)) path)))
        (define matched
          (guard (condition ((begin (log 'matched) condition) => (lambda (x) (list x (p)))))
            (parameterize ((p 'inside))
              (dynamic-wind (lambda () (log 'enter)) (lambda () (raise 'yes))
                            (lambda () (log 'exit))))))
        (define continued
          (with-exception-handler
            (lambda (condition) (log 'outer-handler) (values condition (p)))
            (lambda ()
              (guard (condition ((begin (log 'missed) #f) 'unexpected))
                (parameterize ((p 'resume))
                  (call-with-values (lambda () (raise-continuable 'delegated)) list))))))
        (list matched continued (reverse path))"
        ),
        "((yes outside) (delegated resume) ((enter inside) (exit inside) (matched outside) (missed outside) (outer-handler resume)))",
    );
}

#[test]
fn guard_preserves_multiple_values_and_uses_its_own_control_bindings() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
        (define-library (test guard)
          (import (only (scheme base) define values)
                  (prefix (only (scheme base) guard raise else) private:))
          (export handled normal)
          (begin
            (define (handled call/cc with-exception-handler)
              (private:guard (condition (private:else (values condition 2)))
                (private:raise 1)))
            (define (normal) (private:guard (condition) (values)))))
        (import (test guard))
        (list (call-with-values (lambda () (handled #f #f)) list)
              (call-with-values normal list)
              (guard (condition (condition)) (raise 42)))"
        ),
        "((1 2) () 42)",
    );
}

#[test]
fn sibling_transfers_run_wind_hooks_in_order_and_skip_the_shared_scope() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
          (define path '())
          (define saved #f)
          (define (log x) (set! path (cons x path)))
          (dynamic-wind
            (lambda () (log 'outer-in))
            (lambda ()
              (let ((result
                      (dynamic-wind
                        (lambda () (log 'left-in))
                        (lambda ()
                          (let ((message (call/cc (lambda (k) (set! saved k) 'first))))
                            (log message)
                            message))
                        (lambda () (log 'left-out)))))
                (if (eq? result 'first)
                    (dynamic-wind
                      (lambda () (log 'right-in))
                      (lambda () (saved 'second))
                      (lambda () (log 'right-out))))))
            (lambda () (log 'outer-out)))
          (reverse path)"
        ),
        "(outer-in left-in first left-out right-in right-out left-in second left-out outer-out)",
    );
}

#[test]
fn host_can_resume_collected_multishot_wind_and_parameter_context() {
    let mut vm = Engine::new();
    vm.eval(
        "
        (define saved #f)
        (define events '())
        (define conversions 0)
        (define param (make-parameter 1 (lambda (x) (set! conversions (+ 1 conversions)) (+ x 10))))
        (define (log x) (set! events (cons x events)))
        (parameterize ((param 2))
          (dynamic-wind
            (lambda () (log (list 'before (param))))
            (lambda () (log (call/cc (lambda (k) (set! saved k) 'first))))
            (lambda () (log (list 'after (param))))))
    ",
    )
    .unwrap();
    let saved = vm.procedure("saved").unwrap();
    for n in [2, 3] {
        vm.collect(&[], &[saved]);
        vm.call(saved, &[Value::Integer(n)]).unwrap();
        assert_eq!(vm.eval("(param)").unwrap(), Value::Integer(11));
    }
    assert_eq!(vm.eval("conversions").unwrap(), Value::Integer(2));
    assert_eq!(
        printed(&mut vm, "(reverse events)"),
        "((before 12) first (after 12) (before 12) 2 (after 12) (before 12) 3 (after 12))",
    );
}

#[test]
fn parameter_converters_run_before_any_rebinding_and_wind_preserves_values() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
          (define a (make-parameter 1))
          (define b (make-parameter 2 (lambda (x) (+ x (a)))))
          (list
            (call-with-values
              (lambda ()
                (parameterize ((a 10) (b 20))
                  (dynamic-wind (lambda () (values))
                                (lambda () (values (a) (b)))
                                (lambda () (values 8 9)))))
              list)
            (call-with-values
              (lambda () (parameterize ((a 10)) (values)))
              list)
            (a) (b))"
        ),
        "((10 21) () 1 3)",
    );
}

#[test]
fn returning_handlers_preserve_raise_site_parameters_and_delegate_nested_raises() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
          (define param (make-parameter 0))
          (define order '())
          (define (note x) (set! order (cons x order)))
          (list
            (with-exception-handler
              (lambda (x) (note (list 'outer x (param))) 7)
              (lambda ()
                (with-exception-handler
                  (lambda (x)
                    (note (list 'inner x (param)))
                    (values (raise-continuable 'nested) (param)))
                  (lambda ()
                    (parameterize ((param 42))
                      (list
                        (call-with-values (lambda () (raise-continuable 'a)) list)
                        (call-with-values (lambda () (raise-continuable 'b)) list)))))))
            (reverse order)
            (param))"
        ),
        "(((7 42) (7 42)) ((inner a 42) (outer nested 42) (inner b 42) (outer nested 42)) 0)",
    );
}

#[test]
fn resuming_inside_a_handler_preserves_the_previous_handler_after_collection() {
    let mut vm = Engine::new();
    assert_eq!(
        vm.eval(
            "
        (define saved #f)
        (call/cc
          (lambda (suspend)
            (with-exception-handler
              (lambda (condition) 9)
              (lambda ()
                (with-exception-handler
                  (lambda (condition)
                    (let ((reply (call/cc (lambda (k) (set! saved k) (suspend 0)))))
                      (+ reply (raise-continuable 'nested))))
                  (lambda () (+ 100 (raise-continuable 'outer))))))))
    "
        )
        .unwrap(),
        Value::Integer(0)
    );
    let saved = vm.procedure("saved").unwrap();
    for n in [3, 4] {
        vm.collect(&[], &[saved]);
        assert_eq!(
            vm.call(saved, &[Value::Integer(n)]).unwrap(),
            Value::Integer(n + 109)
        );
    }
}

#[test]
fn returning_noncontinuable_handler_raises_again_and_winds_out_on_escape() {
    let mut vm = Engine::new();
    assert_eq!(
        printed(
            &mut vm,
            "
          (define log '())
          (define (note x) (set! log (cons x log)))
          (define result
            (call/cc
              (lambda (escape)
                (with-exception-handler
                  (lambda (condition)
                    (escape (list (error-object? condition)
                                  (error-object-message condition)
                                  (error-object-irritants condition))))
                  (lambda ()
                    (dynamic-wind
                      (lambda () (note 'in))
                      (lambda ()
                        (with-exception-handler
                          (lambda (condition) (note 'returned))
                          (lambda () (apply error '(\"bad\" 1 2)))))
                      (lambda () (note 'out))))))))
          (list result (reverse log))"
        ),
        "((#t \"bad\" (1 2)) (in returned out))",
    );
}

#[test]
fn hook_failures_unwind_outer_scopes_and_engine_can_be_reused() {
    let mut vm = Engine::new();
    vm.eval("(define path '()) (define (note x) (set! path (cons x path)))")
        .unwrap();
    let error = vm
        .eval(
            "
          (dynamic-wind
            (lambda () (note 'outer-in))
            (lambda ()
              (dynamic-wind
                (lambda () (note 'inner-in) (error \"before failed\"))
                (lambda () (note 'not-entered))
                (lambda () (note 'not-exited))))
            (lambda () (note 'outer-out)))
    ",
        )
        .unwrap_err();
    assert!(error.to_string().contains("before failed"));
    assert_eq!(
        printed(&mut vm, "(reverse path)"),
        "(outer-in inner-in outer-out)"
    );

    assert_eq!(
        printed(
            &mut vm,
            "
          (set! path '())
          (call/cc
            (lambda (escape)
              (with-exception-handler
                (lambda (condition) (note (error-object? condition)) (escape 'caught))
                (lambda ()
                  (dynamic-wind
                    (lambda () (note 'before))
                    (lambda () (note 'body))
                    (lambda () (note 'after) (car '())))))))
          (reverse path)"
        ),
        "(before body after #t)",
    );
}

#[test]
fn instruction_limit_cannot_be_caught_and_clears_the_dynamic_context() {
    let mut vm = Engine::new();
    vm.eval("(define invoked #f) (define param (make-parameter 7))")
        .unwrap();
    vm.set_instruction_limit(Some(100));
    assert!(
        vm.eval(
            "
        (with-exception-handler
          (lambda (x) (set! invoked #t))
          (lambda () (parameterize ((param 20)) (let loop () (loop)))))
    "
        )
        .unwrap_err()
        .to_string()
        .contains("instruction limit exceeded")
    );
    vm.set_instruction_limit(None);
    assert_eq!(vm.eval("invoked").unwrap(), Value::Boolean(false));
    assert_eq!(vm.eval("(param)").unwrap(), Value::Integer(7));
}
