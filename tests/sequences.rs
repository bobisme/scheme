use scheme::{Engine, Value};

#[test]
fn sequence_writes_use_character_offsets_and_support_overlap() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r#"(define original "aλ🙂z")
           (define s (string-copy original))
           (string-set! s 1 #\é)
           (string-copy! s 1 s 0 3)
           (string-fill! s #\λ 1 3)
           (define vec (vector-copy #(1 2 3 4)))
           (vector-copy! vec 1 vec 0 3)
           (vector-fill! vec 'mark 0 2)
           (list original s (substring s 1 3) (string->list s 2)
                 (vector->list vec 1 3)
                 (vector->string (string->vector "plain🙂" 4) 1)
                 (vector-append vec #(end))
                 (make-string 2 #\é) (list->string '(#\a #\🙂)))"#,
    )?;
    assert_eq!(
        vm.write(result)?,
        r#"("aλ🙂z" "aλλ🙂" "λλ" (#\λ #\🙂) (mark 2) "🙂" #(mark mark 2 3 end) "éé" "a🙂")"#
    );
    assert!(vm.eval(r#"(string-set! original 0 #\s)"#).is_err());
    assert!(
        vm.eval(r#"(string-set! (symbol->string 'symbol) 0 #\a)"#)
            .is_err()
    );
    assert!(vm.eval(r#"(string-copy! s 3 "long")"#).is_err());
    assert!(vm.eval("(vector-copy! vec 3 (vector 5 6))").is_err());
    let unchanged = vm.eval("(list s vec)")?;
    assert_eq!(vm.write(unchanged)?, r#"("aλλ🙂" #(mark mark 2 3))"#);
    Ok(())
}

#[test]
fn iteration_zips_shortest_inputs_and_for_each_preserves_order() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r##"(define cycle (list 2))
            (set-cdr! cycle cycle)
            (define visited '())
            (define (visit x y) (set! visited (cons (list x y) visited)))
            (for-each visit '(a b c) cycle)
            (string-for-each visit "λ🙂" "xyz")
            (vector-for-each visit #(2 3) #(4))
            (list (map + '(1 2 3) cycle)
                  (vector-map * #(2 3 4) #(1 2))
                  (string-map (lambda (a b) b) "λ🙂" "a🙂b")
                  (reverse visited)
                  (map + '() cycle))"##,
    )?;
    assert_eq!(
        vm.write(result)?,
        r##"((3 4 5) #(2 6) "a🙂" ((a 2) (b 2) (c 2) (#\λ #\x) (#\🙂 #\y) (2 4)) ())"##
    );
    assert!(vm.eval("(map + cycle)").is_err());
    assert!(vm.eval("(map + '(1 . 2))").is_err());
    assert!(vm.eval(r#"(string-map char->integer "a")"#).is_err());
    Ok(())
}

#[test]
fn resuming_map_does_not_mutate_prior_results() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let first = vm.eval(
        "(define saved #f)
         (map (lambda (x) (if (= x 2) (call/cc (lambda (k) (set! saved k) x)) x))
              (list 1 2 3))",
    )?;
    let saved = vm.procedure("saved")?;
    vm.collect(&[first], &[saved]);
    let second = vm.call(saved, &[Value::Integer(20)])?;
    let third = vm.call(saved, &[Value::Integer(30)])?;
    assert_eq!(vm.write(first)?, "(1 2 3)");
    assert_eq!(vm.write(second)?, "(1 20 3)");
    assert_eq!(vm.write(third)?, "(1 30 3)");
    Ok(())
}
