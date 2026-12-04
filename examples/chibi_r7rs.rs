use std::{
    env, fs,
    process::ExitCode,
    sync::{Arc, Mutex},
};

use scheme::{Engine, Error, Value};

const HARNESS: &str = r#"
(import (scheme base) (scheme cxr))
(define (test-begin . args) #f)
(define (test-end . args) #f)

(define-syntax test
  (syntax-rules ()
    ((_ expected expression)
     (begin
       (record-chibi-start 'expression)
       (let* ((want expected) (actual expression))
         (record-chibi-result (equal? want actual)))))
    ((_ label expected expression) (test expected expression))))

(define-syntax test-assert
  (syntax-rules ()
    ((_ expression)
     (begin
       (record-chibi-start 'expression)
       (record-chibi-result (if expression #t #f))))
    ((_ label expression) (test-assert expression))))

(define-syntax test-values
  (syntax-rules ()
    ((_ expected expression)
     (test (call-with-values (lambda () expected) list)
           (call-with-values (lambda () expression) list)))
    ((_ label expected expression) (test-values expected expression))))

(define-syntax test-error
  (syntax-rules ()
    ((_ argument ...) (record-chibi-skipped-error))))
"#;

struct Group<'a> {
    title: &'a str,
    source: &'a str,
}

// The pinned suite writes group markers at the start of a line. Keep each
// complete group body intact, including any nested groups and Scheme data.
fn groups(source: &str) -> Result<Vec<Group<'_>>, &'static str> {
    let mut groups = Vec::new();
    let mut active = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let next = offset + line.len();
        let marker = line.trim_end();
        if let Some(title) = marker
            .strip_prefix("(test-begin \"")
            .and_then(|marker| marker.strip_suffix("\")"))
        {
            if active.is_empty() && title != "R7RS" {
                return Err("expected the outer R7RS group");
            }
            active.push((title, next));
        } else if marker == "(test-end)" {
            let (title, start) = active.pop().ok_or("unmatched test-end")?;
            if active.len() == 1 {
                groups.push(Group {
                    title,
                    source: &source[start..offset],
                });
            }
        }
        offset = next;
    }
    if !active.is_empty() || groups.is_empty() {
        return Err("missing or unclosed group in the upstream suite");
    }
    Ok(groups)
}

#[derive(Default)]
struct Counts {
    passed: usize,
    failed: usize,
    skipped_errors: usize,
    active: Option<Value>,
}

struct Report {
    counts: Counts,
    details: Option<String>,
}

fn run_group(source: &str) -> scheme::Result<Report> {
    let mut engine = Engine::new();
    let counts = Arc::new(Mutex::new(Counts::default()));
    let active = Arc::clone(&counts);
    engine.register("record-chibi-start", move |args| {
        let [expression] = args else {
            return Err(Error::new("expected one test expression"));
        };
        active.lock().unwrap().active = Some(*expression);
        Ok(Value::Unspecified)
    });
    let results = Arc::clone(&counts);
    engine.register("record-chibi-result", move |args| {
        let [Value::Boolean(passed)] = args else {
            return Err(Error::new("expected a boolean test result"));
        };
        let mut counts = results.lock().unwrap();
        if *passed {
            counts.passed += 1;
        } else {
            counts.failed += 1;
        }
        counts.active = None;
        Ok(Value::Unspecified)
    });
    let skipped = Arc::clone(&counts);
    engine.register("record-chibi-skipped-error", move |_| {
        skipped.lock().unwrap().skipped_errors += 1;
        Ok(Value::Unspecified)
    });
    engine.eval(HARNESS)?;
    engine.set_instruction_limit(Some(2_000_000));
    let result = engine.eval(source);
    let counts = std::mem::take(&mut *counts.lock().unwrap());
    let details = result.err().map(|error| {
        if let Some(expression) = counts.active
            && let Ok(source) = engine.write(expression)
        {
            let short: String = source.chars().take(140).collect();
            let suffix = if short.len() < source.len() {
                "…"
            } else {
                ""
            };
            format!("{error} in {short}{suffix}")
        } else {
            error.to_string()
        }
    });
    Ok(Report { counts, details })
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("Usage: cargo run --example chibi_r7rs -- R7RS-TESTS.SCM")?;
    if args.next().is_some() {
        return Err("expected one Chibi test suite path".into());
    }
    let source = fs::read_to_string(path)?;
    let groups = groups(&source)?;
    let (mut totals, mut stopped) = (Counts::default(), 0);
    let mut complete = 0;
    for group in &groups {
        let Report { counts, details } = run_group(group.source)?;
        totals.passed += counts.passed;
        totals.failed += counts.failed;
        totals.skipped_errors += counts.skipped_errors;
        print!(
            "{}: {} passed, {} failed, {} error checks skipped",
            group.title, counts.passed, counts.failed, counts.skipped_errors
        );
        match details {
            Some(error) => {
                stopped += 1;
                println!(" [stopped: {error}]");
            }
            None if counts.passed > 0 && counts.failed == 0 && counts.skipped_errors == 0 => {
                complete += 1;
                println!(" [passed]");
            }
            None => println!(" [finished with gaps]"),
        }
    }
    println!(
        "{} of {} groups passed, {} stopped. Reached {} assertions: {} passed, {} failed, {} error checks skipped.",
        complete,
        groups.len(),
        stopped,
        totals.passed + totals.failed + totals.skipped_errors,
        totals.passed,
        totals.failed,
        totals.skipped_errors
    );
    Ok(complete == groups.len())
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("chibi_r7rs: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_counts_mismatches_and_skipped_errors() {
        let Report { counts, details } =
            run_group("(test 42 42) (test 42 43) (test-error (error \"expected\"))").unwrap();
        assert!(details.is_none());
        assert_eq!(
            (counts.passed, counts.failed, counts.skipped_errors),
            (1, 1, 1)
        );
    }

    #[test]
    fn aborted_group_preserves_prior_results_and_names_the_stopped_expression() {
        let report = run_group("(test 42 42) (test 42 (missing-feature 42)) (test 42 43)").unwrap();
        assert_eq!(report.counts.passed, 1);
        assert_eq!(report.counts.failed, 0);
        assert!(report.details.unwrap().contains("(missing-feature 42)"));
    }
}
