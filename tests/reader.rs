use scheme::{Engine, Value};

#[test]
fn reader_folds_unquoted_identifiers_and_named_characters() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result = vm.eval(
        r"(#!fold-case begin
             (DEFINE Straße 42)
             (DEFINE FILE 17)
             (list STRASSE ﬁle #\ALARM #\BACKSPACE #\ESCAPE #\DELETE #\X03BB #\A
                   '|MiXeD| 'Σςσ #TRUE #FALSE #U8(1 2)))",
    )?;
    assert_eq!(
        vm.write(result)?,
        r"(42 17 #\x7 #\x8 #\x1b #\x7f #\λ #\A MiXeD |σσσ| #t #f #u8(1 2))"
    );
    assert!(vm.eval("#\\ALARM").is_err());
    assert!(vm.eval("#\\x+7").is_err());
    Ok(())
}

#[test]
fn string_continuations_consume_one_line_ending_and_intraline_whitespace() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let result =
        vm.eval("(list \"ab\\ \t\r\n \tcd\" \"ab\\\r cd\" \"ab\\\n\ncd\" \"ab\\x0;cd\")")?;
    assert_eq!(vm.write(result)?, r#"("abcd" "abcd" "ab\ncd" "ab\x0;cd")"#);
    assert!(vm.eval(r#""ab\ cd""#).is_err());
    assert!(vm.eval(r#""\x;" "#).is_err());
    Ok(())
}

#[test]
fn nul_in_symbols_and_identifiers_round_trips_without_forging_a_mark() -> scheme::Result<()> {
    let mut vm = Engine::new();
    let host = "\0".to_owned() + "0\0" + "1\0host";
    vm.register(&host, |_| Ok(Value::Integer(17)));
    let result = vm.eval(
        r#"(define (|\x0;name|) 42)
           (define out (open-output-string))
           (write (string->symbol "\x0;0\x0;1\x0;host") out)
           (list (|\x0;name|) (|\x0;0\x0;1\x0;host|)
                 (eq? (read (open-input-string (get-output-string out)))
                      '|\x0;0\x0;1\x0;host|))"#,
    )?;
    assert_eq!(vm.write(result)?, "(42 17 #t)");
    let procedure = vm.procedure("\0name")?;
    assert_eq!(vm.call(procedure, &[])?, Value::Integer(42));
    Ok(())
}
