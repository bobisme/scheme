use scheme::{Engine, Value};

#[test]
fn list_copy_copies_only_the_spine_and_list_set_mutates_the_target() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(define original '((head) 1 . tail))
         (define copied (list-copy original))
         (define filled (make-list 3 'fill))
         (list-set! copied 1 2)
         (list-set! filled 0 'first)
         (list original copied (eq? (car original) (car copied))
               (eq? (cdr original) (cdr copied))
               (list-copy 'tail) (make-list 0) filled)",
    )?;
    assert_eq!(
        vm.write(result)?,
        "(((head) 1 . tail) ((head) 2 . tail) #t #f tail () (first fill fill))"
    );
    assert!(vm.eval("(make-list 9223372036854775807)").is_err());
    assert!(vm.eval("(list-set! original 0 'changed)").is_err());
    assert!(vm.eval("(list-set! copied 2 'changed)").is_err());
    Ok(())
}

#[test]
fn searches_preserve_binding_identity_and_compare_keys_in_order() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(define items (list (list 'a) (list 'b) 'c))
         (define entries (list (cons 4 'first) (cons 3 'second)))
         (define seen '())
         (define found
           (apply assoc
             (list 2 entries
               (lambda (key element)
                 (set! seen (cons (list key element) seen))
                 (= (+ key 1) element)))))
         (list (memq (list 'a) items) (eq? (member (list 'b) items) (cdr items))
               (memv 1.0 '(1 1.0 2)) (eq? found (cadr entries))
               (assq 4 entries) (assv 3 entries) (reverse seen))",
    )?;
    assert_eq!(
        vm.write(result)?,
        "(#f #t (1.0 2) #t (4 . first) (3 . second) ((2 4) (2 3)))"
    );
    assert!(vm.eval("(memv 1 '(1) =)").is_err());
    assert!(vm.eval("(member 1 '() #f)").is_err());
    Ok(())
}

#[test]
fn resuming_a_comparator_restores_the_search_and_invalid_cycles_terminate() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        "(define saved #f)
         (member 'wanted '(first second third)
           (lambda (key item)
             (if (eq? item 'second)
                 (call/cc (lambda (k) (set! saved k) #f))
                 #f)))",
    )?;
    assert_eq!(result, Value::Boolean(false));
    let saved = vm.procedure("saved")?;
    vm.collect(&[], &[saved]);
    let result = vm.call(saved, &[Value::Boolean(true)])?;
    assert_eq!(vm.write(result)?, "(second third)");
    assert_eq!(
        vm.call(saved, &[Value::Boolean(false)])?,
        Value::Boolean(false)
    );
    vm.eval("(define cycle (list 'first 'second)) (set-cdr! (cdr cycle) cycle)")?;
    assert_eq!(vm.eval("(list-ref cycle 3)")?, vm.eval("'second")?);
    assert!(vm.eval("(list-copy cycle)").is_err());
    assert!(vm.eval("(member 'missing cycle)").is_err());
    assert!(vm.eval("(member 'missing '(first . tail))").is_err());
    Ok(())
}
