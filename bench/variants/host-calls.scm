(define (run count ignored)
  (let collect ((index 0) (total 0))
    (cond ((>= index count) total)
          (else
           (let* ((reply (host-step index index))
                  (sum (+ reply total)))
             (collect (+ 1 index) sum))))))
