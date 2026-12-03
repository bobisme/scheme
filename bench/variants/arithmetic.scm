(define (advance remaining index accumulator)
  (if (zero? remaining)
      accumulator
      (let* ((scaled (* 31 accumulator))
             (mixed (+ index scaled))
             (next (remainder mixed 65521)))
        (advance (- remaining 1) (+ 1 index) next))))

(define (run count ignored)
  (advance count 0 0))
