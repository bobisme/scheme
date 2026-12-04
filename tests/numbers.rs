use scheme::Engine;

#[test]
fn numeric_notation_preserves_exact_integers_and_real_prefixes() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let values = vm.eval(
        "(list #i1 #x#i-10 #e#b1000 #e9007199254740993.0 #e-9223372036854775808.0
               #e.12e2 #i-0 #d1s2 #i#o3/10 #x10/2 1/4 -InF.0)",
    )?;
    assert_eq!(
        vm.write(values)?,
        "(1.0 -16.0 8 9007199254740993 -9223372036854775808 12 -0.0 100.0 0.375 8 0.25 -inf.0)"
    );
    for syntax in [
        "#e1/2", "#e2.3", "#e1e-99", "#x#b11", "#i#e1", "#d1/-2", "1/0", "1+2i",
    ] {
        assert!(vm.eval(syntax).is_err(), "accepted {syntax}");
    }
    Ok(())
}

#[test]
fn exactness_and_integer_arithmetic_at_machine_boundaries() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let values = vm.eval(
        "(list (= 9007199254740993 9007199254740992.0)
               (> 9007199254740993 9007199254740992.0)
               (< 9223372036854775807 9223372036854775808.0)
               (eqv? -0.0 0.0) (eqv? +nan.0 +nan.0)
               (round -2.5) (round 3.5) (exact -9223372036854775808.0)
               (call-with-values (lambda () (floor/ -7 3)) list)
               (call-with-values (lambda () (truncate/ 7.0 -3)) list)
               (modulo -9223372036854775808 -1)
               (call-with-values (lambda () (exact-integer-sqrt 9223372036854775807)) list)
               (expt -1 9223372036854775807) (expt 2 -4) (/ 3 2) (/ 4 2)
               (gcd -9223372036854775808 4) (lcm 9223372036854775807 99 0))",
    )?;
    assert_eq!(
        vm.write(values)?,
        "(#f #t #t #f #t -2.0 4.0 -9223372036854775808 (-3 2) (-2.0 1.0) 0 (3037000499 5928526806) -1 0.0625 1.5 2 4 0)"
    );
    for syntax in [
        "(exact 9223372036854775808.0)",
        "(exact 1.5)",
        "(expt 2 63)",
        "(floor/ -9223372036854775808 -1)",
    ] {
        assert!(vm.eval(syntax).is_err(), "accepted {syntax}");
    }
    Ok(())
}

#[test]
fn numeric_conversions_and_rational_helpers_respect_the_profile() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let values = vm.eval(
        r##"(list (string->number "-8000000000000000" 16)
                 (number->string -9223372036854775808 16)
                 (string->number "#b11" 16) (number->string -0.0)
                 (string->number "99 " ) (string->number "#e1/2")
                 (numerator -1.5) (denominator -1.5)
                 (rationalize 0.3 0.1) (rationalize -10 3)
                 (rational? +inf.0) (complex? +inf.0) (exact-integer? 2.0)
                 (odd? 3.0) (gcd 6.0 10) (lcm 6.0 10))"##,
    )?;
    assert_eq!(
        vm.write(values)?,
        r#"(-9223372036854775808 "-8000000000000000" 3 "-0.0" #f #f -3.0 2.0 0.3333333333333333 -7 #f #t #f #t 2.0 30.0)"#
    );
    Ok(())
}
