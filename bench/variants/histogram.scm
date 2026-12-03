(define (tally items buckets width)
  (if (pair? items)
      (let* ((item (car items))
             (key (modulo item width))
             (previous (vector-ref buckets key)))
        (vector-set! buckets key (+ previous 1))
        (tally (cdr items) buckets width))
      buckets))

(define (sum-squares buckets count total)
  (if (zero? count)
      total
      (let* ((index (- count 1))
             (value (vector-ref buckets index)))
        (sum-squares buckets index (+ (* value value) total)))))

(define (run width items)
  (sum-squares (tally items (make-vector width 0) width) width 0))
