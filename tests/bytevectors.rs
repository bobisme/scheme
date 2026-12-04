use scheme::{Engine, Value};

#[test]
fn bytevector_literals_round_trip_and_copies_are_independent() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval(
        "(import (scheme base))
         (define literal #u8(#b1 #o10 #xFF #;42 0))
         (define copy (bytevector-copy literal))",
    )?;
    let value = vm.eval("literal")?;
    let printed = vm.write(value)?;
    assert_eq!(printed, "#u8(1 8 255 0)");
    assert_eq!(
        vm.eval(&format!("(equal? literal {printed})"))?,
        Value::Boolean(true)
    );
    assert_eq!(vm.eval("(eqv? literal copy)")?, Value::Boolean(false));
    assert!(vm.eval("(bytevector-u8-set! literal 0 99)").is_err());
    assert!(vm.eval("(bytevector-copy! literal 0 copy)").is_err());
    assert_eq!(
        vm.eval("(bytevector-u8-set! copy 0 99) (bytevector-u8-ref literal 0)")?,
        Value::Integer(1)
    );
    vm.collect(&[], &[]);
    assert_eq!(vm.eval("(bytevector-u8-ref copy 0)")?, Value::Integer(99));
    for bad in [
        "#u8(-1)",
        "#u8(256)",
        "#u8(0.0)",
        "#u8(a)",
        "#u8(1 . 2)",
        "#u8(1",
    ] {
        assert!(vm.eval(bad).is_err(), "{bad}");
    }
    Ok(())
}

#[test]
fn bytevector_copy_handles_overlap_and_checks_before_mutating() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.eval(
        "(define right (bytevector 0 1 2 3 4))
         (define left (bytevector 0 1 2 3 4))
         (bytevector-copy! right 1 right 0 4)
         (bytevector-copy! left 0 left 1 5)
         (bytevector-copy! left 5 right 0 0)",
    )?;
    for bad in [
        "(bytevector-copy! right 4 left 0 2)",
        "(bytevector-copy! right 4 right 0 2)",
        "(bytevector-copy! right 6 left 0 0)",
        "(bytevector-copy! right 0 left 3 2)",
        "(bytevector-copy! right 0 left 0 6)",
        "(bytevector-u8-set! right 0 256)",
        "(bytevector-u8-set! right 5 0)",
        "(bytevector-u8-ref right -1)",
        "(bytevector-u8-ref right 0.0)",
        "(make-bytevector -1)",
    ] {
        assert!(vm.eval(bad).is_err(), "{bad}");
    }
    let value = vm.eval("(list right left (apply bytevector-append (list right left)))")?;
    assert_eq!(
        vm.write(value)?,
        "(#u8(0 0 1 2 3) #u8(1 2 3 4 4) #u8(0 0 1 2 3 1 2 3 4 4))"
    );
    Ok(())
}

#[test]
fn utf8_conversion_uses_byte_bounds_for_decoding_and_character_bounds_for_encoding()
-> scheme::Result<()> {
    let mut vm = Engine::new();
    for source in [
        "(equal? (string->utf8 \"aλ🙂z\" 1 3) #u8(206 187 240 159 153 130))",
        "(string=? (utf8->string #u8(0 206 187 240 159 153 130 0) 1 7) \"λ🙂\")",
        "(string=? (utf8->string (string->utf8 \"\\x0;λ\")) \"\\x0;λ\")",
        "(equal? (string->utf8 \"λ\" 1 1) #u8())",
    ] {
        assert_eq!(vm.eval(source)?, Value::Boolean(true), "{source}");
    }
    for bad in [
        "(utf8->string #u8(206 187) 1)",
        "(utf8->string #u8(192 128))",
        "(utf8->string #u8(237 160 128))",
        "(utf8->string #u8(244 144 128 128))",
        "(utf8->string #u8(240 159 153))",
        "(string->utf8 \"λ\" 2)",
        "(string->utf8 \"αλ\" 1 0)",
        "(string->utf8 \"λ\" 0 2)",
    ] {
        assert!(vm.eval(bad).is_err(), "{bad}");
    }
    Ok(())
}
