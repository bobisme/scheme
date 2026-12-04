use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

use scheme::{Engine, Error, ErrorKind, ReadErrorCode, SourceLocation, Value, check_syntax};

#[test]
fn reader_errors_use_byte_offsets_and_character_columns() {
    let mut vm = Engine::new();
    let source = "; heading\r\n(list 'λ))";
    let error = vm.eval_named("score.scm", source).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Read);
    assert_eq!(error.source_name(), Some("score.scm"));
    assert_eq!(
        error.location(),
        Some(SourceLocation {
            byte_offset: source.len() - 1,
            line: 2,
            column: 10,
        })
    );
    assert_eq!(error.to_string(), "score.scm:2:10: unexpected ')'");

    let error = vm
        .eval_named("score.scm", "; heading\n  (score 1\n")
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "score.scm:2:3: unterminated list (expected ')')"
    );

    let error = vm.eval("\"\\q\"").unwrap_err();
    assert_eq!(error.source_name(), None);
    assert_eq!(error.location().unwrap().column, 3);
    assert_eq!(error.message(), "invalid escape");
}

#[test]
fn diagnostics_identify_the_input_that_failed() {
    let mut vm = Engine::new();
    vm.register_include_source("scores.scm", "\n(define score");
    let error = vm
        .eval_named("app.scm", "(include \"scores.scm\")")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Read);
    assert_eq!(error.source_name(), Some("scores.scm"));
    assert_eq!(error.location().unwrap().line, 2);

    let error = vm
        .eval_named(
            "app.scm",
            "(define input (open-input-string \"1\\n(2\")) (read input) (read input)",
        )
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Read);
    assert_eq!(error.source_name(), Some("<input-port>"));
    assert_eq!(error.location().unwrap().byte_offset, 2);
    assert_eq!(error.location().unwrap().line, 2);
}

#[test]
fn bad_calls_report_the_name_and_expected_arguments() {
    let mut vm = Engine::new();
    let error = vm
        .eval_named("score.scm", "(define (score a b) (+ a b)) (socre 4)")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Runtime);
    assert_eq!(error.message(), "unbound variable: socre");
    assert_eq!(error.location(), None);

    let error = vm.eval("(score 4)").unwrap_err();
    assert_eq!(
        error.message(),
        "score: wrong number of arguments (expected 2, got 1)"
    );
    let score = vm.procedure("score").unwrap();
    assert_eq!(vm.call(score, &[Value::Integer(4)]).unwrap_err(), error);
    let error = vm
        .eval("(define rest-score (lambda (a b . rest) a)) (rest-score 4)")
        .unwrap_err();
    assert_eq!(
        error.message(),
        "rest-score: wrong number of arguments (expected at least 2, got 1)"
    );

    assert_eq!(
        vm.eval("(car 42)").unwrap_err().message(),
        "car: expected a pair, got 42"
    );
    assert_eq!(
        vm.eval("(vector-ref 42 0)").unwrap_err().message(),
        "vector-ref: expected a vector, got 42"
    );
    assert_eq!(vm.eval("(score 4 5)").unwrap(), Value::Integer(9));
}

#[test]
fn hosts_can_distinguish_error_kinds_without_parsing_the_message() {
    let mut vm = Engine::new();
    assert_eq!(vm.eval("(if #t)").unwrap_err().kind(), ErrorKind::Syntax);
    assert_eq!(
        vm.eval("(import (missing library))").unwrap_err().kind(),
        ErrorKind::Library
    );

    vm.register("host-check", |_| Err(Error::new("rejected by host")));
    let error = vm
        .eval("(guard (condition (else (raise condition))) (host-check))")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Host);
    assert_eq!(error.message(), "rejected by host");

    vm.set_instruction_limit(Some(100));
    assert_eq!(
        vm.eval("(let loop () (loop))").unwrap_err().kind(),
        ErrorKind::InstructionLimit
    );
    assert_eq!(vm.eval("(+ 1 2)").unwrap(), Value::Integer(3));
}

fn cli_with_input(args: &[&str], source: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scheme"))
        .args(args)
        .env_remove("FORMAT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn cli_prints_input_position_to_stderr() {
    let output = cli_with_input(&["-"], "; heading\n(+ 1 2\n");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "scheme: <stdin>:2:1: unterminated list (expected ')')\n"
    );
}

#[test]
fn reader_check_handles_comments_and_quoted_delimiters() {
    check_syntax(
        "#| ( ignored #| ); |# |#\n\
         #; '(discarded #\\( \"(\")\n\
         (import (unavailable library))\n\
         (error \"this is read, never evaluated\")\n\
         (list #\\) '|open(quote|)",
    )
    .unwrap();
}

#[test]
fn unclosed_diagnostics_point_to_the_open_form_and_end_of_input() {
    for (input, code, closer) in [
        ("#(", ReadErrorCode::UnclosedVector, ")"),
        ("#u8(", ReadErrorCode::UnclosedBytevector, ")"),
        ("(1 . 2", ReadErrorCode::UnclosedList, ")"),
        ("\"open", ReadErrorCode::UnclosedString, "\""),
        ("|open", ReadErrorCode::UnclosedIdentifier, "|"),
        ("#| open", ReadErrorCode::UnclosedBlockComment, "|#"),
    ] {
        let source = format!("λ\r\n  {input}\r\n");
        let error = check_syntax(&source).unwrap_err();
        assert_eq!(error.code(), code, "{source:?}");
        assert_eq!(code.expected_closer(), Some(closer));
        assert_eq!(
            error.location(),
            Some(SourceLocation {
                byte_offset: 6,
                line: 2,
                column: 3,
            })
        );
        assert_eq!(
            error.end_of_input(),
            Some(SourceLocation {
                byte_offset: source.len(),
                line: 3,
                column: 1,
            })
        );
    }
}

#[test]
fn check_json_keeps_valid_results_and_diagnostics_on_separate_streams() {
    let valid = cli_with_input(
        &["check", "--format", "json", "-"],
        "(error \"do not execute\")",
    );
    assert!(valid.status.success());
    assert!(valid.stderr.is_empty());
    assert_eq!(
        String::from_utf8(valid.stdout).unwrap().trim(),
        r#"{"valid":true,"diagnostics":[],"advice":[]}"#
    );

    let invalid = cli_with_input(&["check", "--json", "-"], "\n(list \"λ\"\n");
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    assert_eq!(
        String::from_utf8(invalid.stderr).unwrap().trim(),
        concat!(
            r#"{"valid":false,"diagnostics":[{"source":"<stdin>","code":"unclosed-list","#,
            r#""message":"unterminated list (expected ')')","location":{"byte_offset":1,"line":2,"column":1},"#,
            r#""excerpt":"(list \"λ\"","expected_closer":")","end_of_input":{"byte_offset":12,"line":3,"column":1},"#,
            r#""last_line_excerpt":"(list \"λ\""}],"advice":[]}"#,
        ),
    );
}

#[test]
fn unexpected_closing_parenthesis_has_its_own_code() {
    let error = check_syntax("(list 1))").unwrap_err();
    assert_eq!(error.code(), ReadErrorCode::UnexpectedCloseParen);
    assert_eq!(error.location().unwrap().byte_offset, 8);
    assert_eq!(error.end_of_input(), None);
}

#[test]
fn invalid_escape_codes_cover_simple_and_hex_escapes() {
    for source in [r#""\q""#, r#""\xQQ;""#] {
        let error = check_syntax(source).unwrap_err();
        assert_eq!(error.code(), ReadErrorCode::InvalidEscape);
        assert_eq!(error.location().unwrap().column, 3);
    }
}
