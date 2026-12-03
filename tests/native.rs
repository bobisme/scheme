use scheme::native::emit_rust;

#[test]
fn emitter_accepts_tail_loops_and_keeps_source_identifiers_out_of_rust() {
    let native = emit_rust(
        "(define (|my operation| k)
           (let run ((x 0) (sum 0))
             (if (= x k) sum
                 (run (+ 1 x) (+ sum (custom-step x x))))))",
        "my operation",
        &["custom-step"],
    )
    .unwrap();
    assert!(native.contains("continue '"));
    assert!(native.contains("hosts[0]"));
    assert!(!native.contains("my operation"));
    assert!(!native.contains("custom-step"));
}

#[test]
fn emitter_rejects_forms_outside_the_native_subset() {
    assert!(emit_rust("(define (a i) (b i)) (define (b i) (a i))", "a", &[]).is_err());
    assert!(emit_rust("(define (entry n) (+ n (entry n)))", "entry", &[]).is_err());
    assert!(emit_rust("(define (entry f n) (f n))", "entry", &[]).is_err());
    assert!(emit_rust("(define (entry n) (set! n 3))", "entry", &[]).is_err());
}

#[test]
fn a_loop_formal_can_shadow_the_loop_name() {
    assert!(emit_rust("(define (entry n) (let f ((f n)) (+ f 2)))", "entry", &[]).is_ok());
}
