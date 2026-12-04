use scheme::{Engine, Value};

#[test]
fn base_comparisons_check_each_argument_and_preserve_case() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval("(import (scheme base))")?;
    for (source, result) in [
        ("(boolean=? #t #t)", true),
        ("(boolean=? #t #t #f)", false),
        ("(symbol=? 'bitBlt (string->symbol \"bitBlt\"))", true),
        ("(symbol=? 'bitBlt 'bitblt)", false),
        ("(apply char<? '(#\\a #\\λ #\\μ))", true),
        ("(char<=? #\\λ #\\λ)", true),
        ("(char>? #\\b #\\b)", false),
        ("(char>=? #\\μ #\\λ #\\λ)", true),
        ("(char=? #\\a #\\A)", false),
        ("(string=? \"λ\" (string-append \"\" \"λ\"))", true),
        ("(string<? \"\" \"a\" \"aa\" \"λ\")", true),
        ("(string<=? \"λ\" \"λ\")", true),
        ("(string>? \"a\" \"a\")", false),
        ("(string>=? \"λ\" \"a\" \"\")", true),
    ] {
        assert_eq!(vm.eval(source)?, Value::Boolean(result), "{source}");
    }
    for source in [
        "(boolean=? #f)",
        "(boolean=? #t #f 0)",
        "(symbol=? 'a \"a\")",
        "(char<?)",
        "(string>? \"a\" #\\a)",
    ] {
        assert!(vm.eval(source).is_err(), "{source}");
    }
    Ok(())
}

fn evaluate(source: &str) -> Value {
    Engine::new().eval(source).unwrap()
}

#[test]
fn do_steps_use_the_old_bindings_and_create_fresh_locations() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let value = vm.eval(
        "(let ((x 4) (saved '()) (if #f) (begin #f) (do-loop #f))
           (do ((x x y) (y 9 x) (i 0 (+ i 1)) (total 1))
               ((= i 3) (list x y total ((car saved)) ((cadr saved)) ((caddr saved))))
             (set! total (+ total 4))
             (set! saved (cons (lambda () total) saved))))",
    )?;
    assert_eq!(vm.write(value)?, "(9 4 13 13 9 5)");
    assert_eq!(vm.eval("(do () (#t))")?, Value::Unspecified);
    assert_eq!(
        vm.eval("(do ((i 0 (+ i 1))) ((= i 100000) i))")?,
        Value::Integer(100000)
    );
    assert!(vm.eval("(do ((i 0) (i 1)) (#t i))").is_err());
    assert!(vm.eval("(do ((i 0 1 2)) (#t i))").is_err());
    Ok(())
}

#[test]
fn case_lambda_selects_the_first_matching_clause_across_calls() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let value = vm.eval(
        "(import (prefix (scheme case-lambda) arity:))
         (define choose
           (let ((state 40))
             (arity:case-lambda
               (() state)
               ((delta) (set! state (+ state delta)) state)
               ((x y . more) (list state x y more)))))
         (define first
           (arity:case-lambda
             ((x . rest) 'earlier)
             ((x y) 'later)))
         (list (procedure? choose) (choose) (apply choose '(2))
               (call-with-values (lambda () (values 8 9 10)) choose)
               (first 1 2))",
    )?;
    assert_eq!(vm.write(value)?, "(#t 40 42 (42 8 9 (10)) earlier)");
    let choose = vm.procedure("choose")?;
    vm.eval("(set! choose #f)")?;
    vm.collect(&[], &[choose]);
    assert_eq!(vm.call(choose, &[Value::Integer(3)])?, Value::Integer(45));
    assert_eq!(vm.call(choose, &[])?, Value::Integer(45));

    let value = vm.eval(
        "(call-with-values
           (lambda () (call/cc (arity:case-lambda (() #f) ((k) (k 7 8)))))
           list)",
    )?;
    assert_eq!(vm.write(value)?, "(7 8)");
    assert_eq!(
        vm.eval(
            "(define (run n) (next n 0))
                 (define next (arity:case-lambda
                   ((n) (run n))
                   ((n count) (if (zero? n) count (next (- n 1) (+ count 1))))))
                 (next 100000)"
        )?,
        Value::Integer(100000)
    );
    assert_eq!(
        vm.eval(
            "(with-exception-handler
                  (arity:case-lambda ((condition) condition))
                  (arity:case-lambda (() (raise-continuable 42))))"
        )?,
        Value::Integer(42)
    );
    let error = vm
        .eval("((arity:case-lambda (() 1) ((x y) 2)) 'unmatched)")
        .unwrap_err();
    assert!(error.to_string().contains("wrong number of arguments"));
    assert!(vm.eval("((arity:case-lambda))").is_err());
    assert!(vm.eval("(arity:case-lambda ((x x) x))").is_err());
    assert!(vm.eval("(arity:case-lambda ((x)))").is_err());
    Ok(())
}

#[test]
fn syntax_error_reports_macro_input_during_expansion() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval(
        "(import (rename (only (scheme base) syntax-error) (syntax-error reject)))
             (define observed 0)",
    )?;
    let error = vm
        .eval(
            "(define-syntax expect-name
                  (syntax-rules () ((_ data) (reject \"expected an identifier\" data))))
               (set! observed 1)
               (if #f (expect-name (set! observed 2)))",
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "syntax-error: expected an identifier (set! observed 2)"
    );
    assert_eq!(vm.eval("observed")?, Value::Integer(0));
    assert!(vm.eval("(reject 42)").is_err());
    Ok(())
}

#[test]
fn closures_share_locations_and_tail_calls_reuse_frames() {
    assert_eq!(
        evaluate(
            "(define (make x)
               (define (bump d) (set! x (+ x d)) x)
               bump)
             (define a (make 3))
             (define b (make 20))
             (a 5)
             (let loop ((i 100000) (n 0))
               (if (= i 0) (+ n (a 2) (b 4))
                   (apply loop (list (- i 1) (+ n 1)))))"
        ),
        Value::Integer(100034)
    );
}

#[test]
fn continuation_can_be_called_multiple_times_with_shared_state() {
    let mut vm = Engine::new();
    let source = "(define saved #f)
                  (let ((x 0))
                    (call/cc (lambda (k) (set! saved k)))
                    (set! x (+ x 1))
                    x)";
    assert_eq!(vm.eval(source).unwrap(), Value::Integer(1));
    assert_eq!(vm.eval("(saved #f)").unwrap(), Value::Integer(2));
    let saved = vm.procedure("saved").unwrap();
    vm.collect(&[], &[saved]);
    assert_eq!(vm.call(saved, &[Value::Nil]).unwrap(), Value::Integer(3));
    assert_eq!(
        vm.eval("(+ 10 (call/cc (lambda (k) (+ 1 (k 4)))))")
            .unwrap(),
        Value::Integer(14)
    );
}

#[test]
fn packed_arguments_have_normal_pair_identity_and_mutation() {
    let mut vm = Engine::new();
    vm.eval(
        "(define stored #f)
             (define (run n data)
               (if (null? data)
                   (if (pair? stored) (+ (car stored) (cadr stored)) 0)
                   (begin (set-car! data n) (set! stored data)
                          (if (equal? data (list n 11)) 1 0))))",
    )
    .unwrap();
    let run = vm.procedure("run").unwrap();
    assert_eq!(vm.call_i32_list(run, 42, &[10, 11]).unwrap(), 1);
    vm.collect(&[], &[run]);
    assert_eq!(vm.call_i32_list(run, 0, &[]).unwrap(), 53);
}

#[test]
fn collection_preserves_roots_and_rejects_reused_handles() {
    let mut vm = Engine::new();
    let stale = vm.eval("(cons 1 2)").unwrap();
    let root = vm.eval("(cons 'answer 42)").unwrap();
    vm.collect(&[root], &[]);
    let fresh = vm.cons(Value::Integer(5), Value::Nil);
    assert_eq!(vm.write(root).unwrap(), "(answer . 42)");
    assert_eq!(vm.write(fresh).unwrap(), "(5)");
    assert!(vm.write(stale).is_err());
}

#[test]
fn packed_list_calls_reuse_collected_slots_even_below_persistent_roots() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.register("observe", |args| Ok(args[0]));
    vm.eval(
        "(define (pure n items) (car (cons n items)))
         (define (escapes n items) (observe (car (cons n items))))",
    )?;
    let pure = vm.procedure("pure")?;
    let escapes = vm.procedure("escapes")?;
    let stale = vm.cons(Value::Integer(1), Value::Nil);
    let keeper = vm.cons(Value::Integer(2), Value::Nil);
    vm.collect(&[keeper], &[pure, escapes]);
    let occupied = vm.heap_stats().occupied_objects;
    for value in 0..16 {
        assert_eq!(vm.call_i32_list(pure, value, &[10])?, i64::from(value));
        assert_eq!(vm.heap_stats().occupied_objects, occupied);
    }

    let mut warm_capacity = 0;
    for group in 0..12 {
        for item in 0..64 {
            assert_eq!(vm.call_i32_list(escapes, item, &[10])?, i64::from(item));
        }
        vm.collect(&[keeper], &[pure, escapes]);
        let stats = vm.heap_stats();
        assert_eq!(stats.occupied_objects, occupied);
        assert_eq!(stats.packed_words, 0);
        if group == 0 {
            warm_capacity = stats.reserved_slot_bytes;
        } else {
            assert_eq!(stats.reserved_slot_bytes, warm_capacity);
        }
    }
    assert_eq!(vm.write(keeper)?, "(2)");
    assert!(vm.write(stale).is_err());
    Ok(())
}

#[test]
fn host_values_allocated_in_a_reused_slot_survive_escaping_calls() -> scheme::Result<()> {
    use std::sync::{Arc, Mutex};

    let mut vm = Engine::new();
    let saved = Arc::new(Mutex::new(Value::Nil));
    let retained = Arc::clone(&saved);
    vm.register("keep", move |args| {
        *retained.lock().unwrap() = args[0];
        Ok(Value::Integer(0))
    });
    vm.eval("(define (entry n items) (keep (cons n items)))")?;
    let entry = vm.procedure("entry")?;
    let expired = vm.cons(Value::Integer(99), Value::Nil);
    vm.collect(&[], &[entry]);

    assert_eq!(vm.call_i32_list(entry, 7, &[8, 9])?, 0);
    let escaped = *saved.lock().unwrap();
    vm.collect(&[escaped], &[entry]);
    assert_eq!(vm.write(escaped)?, "(7 8 9)");
    assert!(vm.write(expired).is_err());
    vm.collect(&[], &[entry]);
    assert!(vm.write(escaped).is_err());
    Ok(())
}

#[test]
fn modular_folds_agree_with_instruction_limited_execution() {
    let mut vm = Engine::new();
    for (a, b) in [
        (3, 257),
        (31, 65521),
        (0, 1),
        (11, 65536),
        (-2, -7),
        (56, 11111),
        (2_147_483_648i64, 4_294_967_295i64),
    ] {
        vm.eval(&format!(
            "(define (run end unused)
               (let recurse ((i 0) (sum 7))
                 (if (= end i) sum
                   (recurse (+ i 1) (modulo (+ (* sum {a}) i) {b})))))"
        ))
        .unwrap();
        let run = vm.procedure("run").unwrap();
        for count in [0, 1, 8, 97, 4096] {
            vm.set_instruction_limit(None);
            let fast = vm.call_i32_list(run, count, &[]).unwrap();
            vm.set_instruction_limit(Some(400_000));
            assert_eq!(vm.call_i32_list(run, count, &[]).unwrap(), fast);
        }
    }
}

#[test]
fn vector_updates_before_an_error_remain_visible() {
    let mut vm = Engine::new();
    vm.eval(
        "(define counts (make-vector 4 3))
             (define (run n items)
                (let ((v counts))
                  (let fill ((data items))
                    (unless (null? data)
                      (let ((k (modulo (car data) n)))
                        (vector-set! v k (+ 2 (vector-ref v k)))
                        (fill (cdr data)))))
                  (vector-ref v 0)))",
    )
    .unwrap();
    let run = vm.procedure("run").unwrap();
    assert!(vm.call_i32_list(run, 7, &[0, 1, 5]).is_err());
    assert_eq!(vm.eval("(vector-ref counts 0)").unwrap(), Value::Integer(5));
    assert_eq!(vm.eval("(vector-ref counts 1)").unwrap(), Value::Integer(5));
}

#[test]
fn loops_with_shadowed_primitives_preserve_scheme_bindings() {
    assert_eq!(
        evaluate(
            "(let ((+ -))
                     (let go ((i 5) (sum 0))
                       (if (= i 0) sum (go (+ i 1) (modulo (+ (* sum 3) i) 11)))))"
        ),
        Value::Integer(3)
    );
}

#[test]
fn malformed_input_and_unbounded_execution_report_errors() {
    let mut vm = Engine::new();
    assert!(vm.eval("(define (run").is_err());
    assert!(vm.eval("(vector-ref (vector 1 2) -1)").is_err());
    vm.set_instruction_limit(Some(200));
    assert!(
        vm.eval("(let loop () (loop))")
            .unwrap_err()
            .to_string()
            .contains("instruction limit")
    );
    assert_eq!(vm.eval("(+ 1 2)").unwrap(), Value::Integer(3));
}

#[test]
fn macro_expansions_preserve_use_site_and_definition_site_bindings() {
    let mut vm = Engine::new();
    vm.eval(
        "(define-syntax swap!
               (syntax-rules ()
                 ((_ a b) (let ((temporary a)) (set! a b) (set! b temporary)))))
             (define-syntax add (syntax-rules () ((_ x ...) (+ x ...))))
             (define-syntax rows
               (syntax-rules () ((_ (x ...) ...) (list (list x ...) ...))))",
    )
    .unwrap();
    let result = vm
        .eval(
            "(let ((temporary 8) (b 6) (+ -) (list vector))
                            (swap! temporary b)
                            (rows ((add temporary b) 42) () (temporary b)))",
        )
        .unwrap();
    assert_eq!(vm.write(result).unwrap(), "((14 42) () (6 8))");
}

#[test]
fn quasiquote_splices_lists_and_vectors_and_case_passes_its_key() {
    let mut vm = Engine::new();
    let value = vm
        .eval(
            "(let ((x '(1 2)))
                          (case 'answer
                            ((no) #f)
                            ((answer) => (lambda (key)
                              `(,key #(0 ,@x 3) (a . ,(car x)))))))",
        )
        .unwrap();
    assert_eq!(vm.write(value).unwrap(), "(answer #(0 1 2 3) (a . 1))");
}

#[test]
fn calls_with_values_invoke_the_consumer_with_the_produced_arity() {
    assert_eq!(
        evaluate(
            "(call-with-values
                     (lambda () (call/cc (lambda (k) (k 3 4 5))))
                     (lambda (first . rest) (+ first (apply + rest))))"
        ),
        Value::Integer(12)
    );
    assert_eq!(
        evaluate("(call-with-values (lambda () (values)) +)"),
        Value::Integer(0)
    );
}

#[test]
fn integer_entry_preserves_arity_arithmetic_and_heap_ownership() {
    let mut vm = Engine::new();
    vm.eval("(define (run n items) (- 42 n))").unwrap();
    let run = vm.procedure("run").unwrap();
    assert_eq!(vm.call_i32_list(run, -2, &[]).unwrap(), 44);
    assert_eq!(vm.call_i32_list(run, 3, &[1, 2]).unwrap(), 39);
    assert!(vm.call(run, &[Value::Integer(3)]).is_err());
    assert!(Engine::new().call_i32_list(run, 3, &[]).is_err());
    vm.set_instruction_limit(Some(1));
    assert!(vm.call_i32_list(run, 3, &[]).is_err());
}

#[test]
fn host_calls_preserve_order_and_observe_rebinding() {
    use std::cell::RefCell;
    thread_local! {
        static TRACE: RefCell<Vec<(i32, i32)>> = const { RefCell::new(Vec::new()) };
    }
    fn host(a: i32, b: i32) -> i32 {
        TRACE.with_borrow_mut(|trace| trace.push((a, b)));
        a + b
    }
    let mut vm = Engine::new();
    vm.register_i32("host", host);
    vm.eval(
        "(define (run stop unused)
               (let sum ((i -1) (result 2))
                 (if (= i stop) result
                   (sum (+ i 1) (+ result (host 6 i))))))",
    )
    .unwrap();
    let run = vm.procedure("run").unwrap();
    assert_eq!(vm.call_i32_list(run, 3, &[]).unwrap(), 28);
    TRACE.with_borrow(|trace| assert_eq!(*trace, [(6, -1), (6, 0), (6, 1), (6, 2)]));
    vm.eval("(define (host a b) (- a b))").unwrap();
    assert_eq!(vm.call_i32_list(run, 3, &[]).unwrap(), 24);
}

#[test]
fn multiple_value_bindings_accept_rest_arguments_and_respect_scope() {
    assert_eq!(
        evaluate(
            "(define-values (x y) (values 2 3))
                   (let-values (((x y . rest) (values 5 6 7))
                                ((z) (values (+ x y))))
                     (let*-values (((x) (values (+ x y))) ((w) (values (+ z x))))
                       (+ w (car rest))))"
        ),
        Value::Integer(23)
    );
}

#[test]
fn an_embedded_callback_can_capture_host_state() {
    let mut vm = Engine::new();
    let prefix = String::from("five");
    vm.register("match-length", move |args| {
        let [arg] = args else {
            return Err(scheme::Error::new("expected one argument"));
        };
        Ok(Value::Boolean(arg.as_integer()? == prefix.len() as i64))
    });
    assert_eq!(vm.eval("(match-length 4)").unwrap(), Value::Boolean(true));
}

#[test]
fn captures_created_after_a_continuation_share_the_original_location() {
    let mut vm = Engine::new();
    vm.eval(
        "(define resume #f)
             (define mutate #f)
             (define (run n items)
               (let ((x n))
                 (call/cc (lambda (k) (set! resume k)))
                 (set! mutate (lambda () (lambda () (set! x (+ x 1)) x)))
                 x))",
    )
    .unwrap();
    assert_eq!(vm.eval("(run 10 '())").unwrap(), Value::Integer(10));
    assert_eq!(vm.eval("((mutate))").unwrap(), Value::Integer(11));
    assert_eq!(vm.eval("(resume #f)").unwrap(), Value::Integer(11));
}

#[test]
fn reusing_a_tail_frame_keeps_old_parameter_locations_distinct() {
    assert_eq!(
        evaluate(
            "(let loop ((i 0) (saved '()))
                    (if (= i 3)
                        (+ ((car saved)) ((cadr saved)) ((caddr saved)))
                        (loop (+ i 1)
                              (cons (lambda () (set! i (+ i 10)) i) saved))))"
        ),
        Value::Integer(33)
    );
}

#[test]
fn direct_operands_snapshot_the_left_value_before_a_side_effect() {
    assert_eq!(
        evaluate("(let ((x 10)) (+ x (begin (set! x 20) x)))"),
        Value::Integer(30)
    );
}
