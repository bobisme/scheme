use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use scheme::{Engine, Error, HeapStats, Value};

const ITEMS: usize = 24;
const BUCKETS: usize = 4;

const LIBRARY: &str = r#"
(define-library (example rolling-metrics)
  (import (scheme base))
  (export record-batch)
  (begin
    (define counters (make-vector 4 0))
    (define batches 0)
    (define (record-batch bucket samples weight)
      (let ((total
             (let loop ((pending samples) (sum 0))
               (if (null? pending) sum
                   (loop (cdr pending) (+ sum (weight (car pending) bucket)))))))
        (let ((next (+ (vector-ref counters bucket) total)))
          (vector-set! counters bucket next)
          (set! batches (+ batches 1))
          (+ batches next))))))
"#;
const PROGRAM: &str = r#"
(import (example rolling-metrics))
(define (ingest bucket samples)
  (record-batch bucket samples host-weight))
"#;

struct Batch {
    bucket: i32,
    samples: [i32; ITEMS],
    expected: i64,
}

fn weight(sample: i64, bucket: i64) -> i64 {
    (sample + 3) * (bucket + 1)
}

fn build_batch(index: usize, counters: &mut [i64; BUCKETS]) -> Batch {
    let bucket = index % BUCKETS;
    let samples = std::array::from_fn(|item| ((index as u64 * 13 + item as u64 * 7) % 509) as i32);
    counters[bucket] += samples
        .iter()
        .map(|&sample| weight(i64::from(sample), bucket as i64))
        .sum::<i64>();
    Batch {
        bucket: bucket as i32,
        samples,
        expected: counters[bucket] + index as i64 + 1,
    }
}

fn report_heap(label: &str, stats: HeapStats) {
    println!(
        "{label}: {} occupied objects, {} packed words, {} reserved slot bytes",
        stats.occupied_objects, stats.packed_words, stats.reserved_slot_bytes
    );
}

fn percentile(samples: &mut [f64], percentile: usize) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[(samples.len() * percentile).div_ceil(100) - 1]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let groups = args.next().map_or(Ok(48), |text| text.parse::<usize>())?;
    let calls = args.next().map_or(Ok(1024), |text| text.parse::<usize>())?;
    if groups == 0 || calls == 0 || args.next().is_some() {
        return Err(
            "usage: long_lived_embedding [positive groups] [positive calls per group]".into(),
        );
    }
    let total = groups
        .checked_mul(calls)
        .filter(|&total| total <= i32::MAX as usize)
        .ok_or("too many calls")?;
    let calls_to_host = Arc::new(AtomicU64::new(0));
    let observed = Arc::clone(&calls_to_host);

    let setup = Instant::now();
    let mut engine = Engine::new();
    engine.register("host-weight", move |args| {
        let [sample, bucket] = args else {
            return Err(Error::new("expected a sample and bucket"));
        };
        observed.fetch_add(1, Ordering::Relaxed);
        Ok(Value::Integer(weight(
            sample.as_integer()?,
            bucket.as_integer()?,
        )))
    });
    engine.eval(LIBRARY)?;
    engine.eval(PROGRAM)?;
    let procedure = engine.procedure("ingest")?;
    println!(
        "source load and entry lookup: {} ns",
        setup.elapsed().as_nanos()
    );

    let mut counters = [0; BUCKETS];
    let mut warm = Vec::new();
    warm.try_reserve_exact(groups)?;
    let mut input = Vec::new();
    input.try_reserve_exact(calls)?;
    let mut collection = Duration::ZERO;
    engine.collect(&[], &[procedure]);
    report_heap("before calls", engine.heap_stats());
    let mut peak = engine.heap_stats();
    for group in 0..groups {
        input.extend((group * calls..(group + 1) * calls).map(|i| build_batch(i, &mut counters)));
        let start = Instant::now();
        for batch in &input {
            let result = engine.call_i32_list(procedure, batch.bucket, &batch.samples)?;
            assert_eq!(result, batch.expected);
        }
        warm.push(start.elapsed().as_nanos() as f64 / calls as f64);
        input.clear();
        let used = engine.heap_stats();
        peak.occupied_objects = peak.occupied_objects.max(used.occupied_objects);
        peak.packed_words = peak.packed_words.max(used.packed_words);
        peak.reserved_slot_bytes = peak.reserved_slot_bytes.max(used.reserved_slot_bytes);
        let start = Instant::now();
        engine.collect(&[], &[procedure]);
        collection += start.elapsed();
    }
    assert_eq!(
        calls_to_host.load(Ordering::Relaxed),
        total as u64 * ITEMS as u64
    );
    let median = percentile(&mut warm, 50);
    let p95 = percentile(&mut warm, 95);
    println!(
        "{total} checked calls and {} Rust callbacks. Group averages per call: median {median:.0} ns, p95 {p95:.0} ns",
        total * ITEMS,
    );
    println!(
        "collection ns per checked call: {}",
        collection.as_nanos() / total as u128
    );
    report_heap("maximum before collection", peak);
    report_heap("after final collection", engine.heap_stats());
    Ok(())
}
