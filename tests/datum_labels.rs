use scheme::Engine;

#[test]
fn printers_distinguish_cycle_labels_from_sharing() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r#"(import (prefix (scheme write) io:))
           (define (render printer object)
             (let ((out (open-output-string)))
               (printer object out)
               (get-output-string out)))
           (define pair (list 1 2))
           (define siblings (list pair pair))
           (define cycle (vector #f))
           (vector-set! cycle 0 (cons 'a cycle))
           (list (render io:write siblings) (render io:write-shared siblings)
                 (render io:write-simple siblings) (render io:write cycle)
                 (render io:display cycle)
                 (guard (err (else 'cycle)) (render io:write-simple cycle)))"#,
    )?;
    assert_eq!(
        vm.write(result)?,
        r##"("((1 2) (1 2))" "(#0=(1 2) #0#)" "((1 2) (1 2))" "#0=#((a . #0#))" "#0=#((a . #0#))" cycle)"##
    );
    Ok(())
}

#[test]
fn datum_labels_preserve_identity_through_read_write_quote_and_collection() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r##"(import (scheme read) (scheme write))
            (define original (read (open-input-string "#0=#1=#((a . #0#) #1#)")))
            (define out (open-output-string))
            (write-shared original out)
            (define copied (read (open-input-string (get-output-string out))))
            (define quoted
              (list '#122222222222222222222222222222=(abc)
                    '#122222222222222222222222222222#))
            (define quoted-cycle '#7=(3 . #7#))
            (define adjacent (read (open-input-string "(#8=(1)#8##8#)")))
            (list (eq? original (vector-ref original 1))
                  (eq? copied (cdr (vector-ref copied 0)))
                  (eq? copied (vector-ref copied 1))
                  (equal? original copied)
                  (eq? (car quoted) (cadr quoted))
                  (eq? quoted-cycle (cdr quoted-cycle))
                  (eq? (car adjacent) (caddr adjacent))
                  (guard (err (else 'immutable)) (set-car! quoted-cycle 4)))"##,
    )?;
    assert_eq!(vm.write(result)?, "(#t #t #t #t #t #t #t immutable)");
    let cycle = vm.eval("copied")?;
    vm.collect(&[cycle], &[]);
    assert_eq!(vm.write(cycle)?, "#0=#((a . #0#) #0#)");
    Ok(())
}

#[test]
fn malformed_labels_raise_read_errors_and_scope_stops_at_each_datum() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r##"(define (bad? source)
              (guard (err (else (read-error? err)))
                (read (open-input-string source))
                #f))
            (define port (open-input-string "#0=(first) #0#"))
            (define first (read port))
            (list first (guard (err (else (read-error? err))) (read port))
                  (bad? "#2=#2#") (bad? "#2=#3=#2#") (bad? "#2#")
                  (bad? "(#2# #2=(a))") (bad? "(#2=a #02=b)")
                  (bad? "(#;#2=a #2#)"))"##,
    )?;
    assert_eq!(vm.write(result)?, "((first) #t #t #t #t #t #t #t)");
    assert!(vm.eval("#1=(begin 1 #1#)").is_err());
    assert!(vm.eval("`(#1=(1 . #1#))").is_err());
    Ok(())
}
