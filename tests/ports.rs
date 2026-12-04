use scheme::{Engine, Value};

#[test]
fn base_distinguishes_datum_read_errors_from_other_conditions() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r#"(import (only (scheme base) file-error? read-error? error-object?) (scheme read))
           (define ordinary (guard (exn (else exn)) (error "boom")))
           (define malformed (guard (exn (else exn)) (read (open-input-string "("))))
           (define closed (open-input-string "datum"))
           (close-input-port closed)
           (define invalid-port (guard (exn (else exn)) (read closed)))
           (list (file-error? ordinary) (read-error? ordinary) (error-object? ordinary)
                 (file-error? malformed) (read-error? malformed) (error-object? malformed)
                 (file-error? invalid-port) (read-error? invalid-port) (error-object? invalid-port)
                 (file-error? 42) (read-error? #f))"#,
    )?;
    assert_eq!(vm.write(result)?, "(#f #f #t #f #t #t #f #f #t #f #f)");
    assert!(vm.eval("(import (scheme file))").is_err());
    Ok(())
}

#[test]
fn default_ports_are_engine_local_parameters_restored_with_continuations() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(import (scheme base) (scheme write))
         (define saved #f)
         (define default (current-output-port))
         (define out (open-output-string))
         (parameterize ((current-output-port out))
           (display (call/cc (lambda (k) (set! saved k) 1)))
           (write-char #\\λ))
         (eq? default (current-output-port))",
    )?;
    assert_eq!(result, Value::Boolean(true));
    let saved = vm.procedure("saved")?;
    vm.collect(&[], &[saved]);
    assert_eq!(vm.call(saved, &[Value::Integer(2)])?, Value::Boolean(true));
    let value = vm.eval(
        "(list (get-output-string out)
                            (get-output-string (current-output-port))
                            (get-output-string (current-error-port))
                            (eof-object? (read-char)))",
    )?;
    assert_eq!(vm.write(value)?, "(\"1λ2λ\" \"\" \"\" #t)");
    Ok(())
}

#[test]
fn datum_reads_share_the_text_cursor_and_preserve_reader_directives() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r##"(import (scheme base) (scheme read) (scheme write))
           (define input (open-input-string "#!fold-case ALPHA BETA\r\nλ🙂\nlast"))
           (define a (read input))
           (define b (read input))
           (define line (read-line input))
           (define peek (peek-char input))
           (define unicode (read-string 2 input))
           (define empty (read-line input))
           (define last (read-line input))
           (list a b line peek unicode empty last (eof-object? (read input)))"##,
    )?;
    assert_eq!(
        vm.write(result)?,
        "(alpha beta \"\" #\\λ \"λ🙂\" \"\" \"last\" #t)"
    );
    let result = vm.eval(
        r#"(define out (open-output-string))
           (define data (list (string->symbol "a b|c") "nul:\x0;" #\x0 #u8(1 2) +inf.0))
           (write data out)
           (let ((copy (read (open-input-string (get-output-string out)))))
             (set-car! copy (car data))
             (equal? copy data))"#,
    )?;
    assert_eq!(result, Value::Boolean(true));
    Ok(())
}

#[test]
fn malformed_reads_raise_typed_conditions_and_closed_ports_raise_errors() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(import (scheme base) (scheme read))
         (define closed (open-input-string \"x\"))
         (close-port closed)
         (close-input-port closed)
         (list
           (guard (c (else (list (error-object? c) (read-error? c))))
             (apply read (list (open-input-string \"(\"))))
           (guard (c (else (list (error-object? c) (read-error? c))))
             (read-char closed))
           (input-port-open? closed)
           (input-port? closed))",
    )?;
    assert_eq!(vm.write(result)?, "((#t #t) (#t #f) #f #t)");
    Ok(())
}

#[test]
fn binary_ports_check_ranges_before_consuming_and_keep_output_after_close() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(define input (open-input-bytevector #u8(1 2 3 4)))
         (define out (open-output-bytevector))
         (define target (make-bytevector 4 9))
         (parameterize ((current-input-port input) (current-output-port out))
           (define invalid (guard (c (else 'invalid)) (read-bytevector! target input 2 5)))
           (define first (peek-u8))
           (define count (read-bytevector! target input 1 3))
           (write-bytevector target out 1 3)
           (write-u8 (read-u8))
           (write-bytevector (read-bytevector 5))
           (close-output-port out)
           (list invalid first count target (get-output-bytevector out)
                 (eof-object? (read-u8))))",
    )?;
    assert_eq!(
        vm.write(result)?,
        "(invalid 1 2 #u8(9 1 2 9) #u8(1 2 3 4) #t)"
    );
    Ok(())
}

#[test]
fn call_with_port_preserves_values_and_closes_on_normal_return() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(define p (open-output-string))
         (define q (open-output-string))
         (define received
           (call-with-values (lambda ()
             (call-with-port p (lambda (out) (write-char #\\a out) (values 3 4))))
             list))
         (call/cc (lambda (escape)
           (call-with-port q (lambda (out) (escape #f)))))
         (list received (get-output-string p) (output-port-open? p) (output-port-open? q))",
    )?;
    assert_eq!(vm.write(result)?, "((3 4) \"a\" #f #t)");
    Ok(())
}
