use scheme::Engine;

fn main() -> scheme::Result<()> {
    let mut engine = Engine::new();
    engine.register_i32("host-step", |item, index| item + index);

    engine.eval(
        "(define-library (example scoring)
           (import (scheme base))
           (export with-offset)
           (begin
             (define offset 2)
             (define-syntax with-offset
               (syntax-rules ()
                 ((_ value) (+ value offset))))))

         (define-library (example app)
           (import (scheme base) (example scoring))
           (export score)
           (begin
             (define (score n items step)
               (with-offset (step (car items) n)))))

         (import (example app))
         (define (run n items) (score n items host-step))",
    )?;

    let run = engine.procedure("run")?;
    assert_eq!(engine.call_i32_list(run, 30, &[10])?, 42);
    Ok(())
}
