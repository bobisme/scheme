# Scheme

An embeddable Scheme runtime written in Rust. The library has zero dependencies and
forbids unsafe code. Each engine owns its top-level environment, heap, and bytecode.

```rust
use scheme::Engine;

fn main() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.register_i32("host-step", |item, index| item + index);
    vm.eval("(define (run n items) (host-step n (car items)))")?;
    let run = vm.procedure("run")?;
    assert_eq!(vm.call_i32_list(run, 40, &[2])?, 42);
    Ok(())
}
```

Use `Engine::call` for general Scheme values and `Engine::register` for Rust
closures. A `Procedure` resolves the callable value once, so later rebinding
the name leaves that handle pointing to its original value. Values and
procedures with heap references belong to their originating engine. Pass any
handles retained by Rust to `Engine::collect` as roots. The two typed list
call methods normally reclaim temporary input and heap allocations when they
return. The runtime retains allocations that may have escaped through a write
or a general host callback until explicit collection.

```sh
cargo run --release -- program.scm
printf '(+ 20 22)\n' | cargo run --release
just check
```

## Language coverage

The current runtime implements an R7RS-small subset. It includes lexical
closures, proper tail calls for supported tail positions, mutable pairs and
vectors, fixed-width exact integers, flonums, quasiquotation, multiple values,
first-class continuations, and top-level `syntax-rules` with nested ellipses
and hygienic local binders. `(import (scheme base))` accepts the implemented
base bindings, which are also available in the initial embedding environment.

Full R7RS-small conformance remains open. In particular, the runtime needs the
library system and remaining standard libraries, local syntax bindings, ports,
parameters, exception handlers, `dynamic-wind`, records, bytevectors, numeric
and reader extensions, and full conformance testing. Exact integers use checked
64-bit arithmetic. Code and interned symbols remain resident for the life of
the engine. An optional bytecode instruction limit bounds VM dispatches per
entry, leaving the work inside individual primitives and host calls outside
that limit.

## Benchmarks

The adapter builds against the adjacent `script-bench` crate and uses its
Scheme sources, host functions, checksums, and timing harness directly.
`SCRIPT_BENCH_ROOT` can point to a different checkout. The adapter has its own
build output under this repository's `target/bench` directory.

```sh
taskset -c 8 ./bench/run bench --samples 50 --warmup-batches 16
./bench/compare 8 > comparison.jsonl
./bench/run score transfer-ledger ../script-bench/workloads/scheme/transfer-ledger.scm
```

The compiler recognizes a small set of loop shapes with guarded fast paths
for exact integer reductions, typed host calls, and indexed vector updates.
The normal VM handles other cases and runs with instruction accounting when a
limit is configured. Rust input slices are copied into a packed mutable Scheme
list, with per-pair overrides for `set-car!` and `set-cdr!`. Pure affine
modular recurrences compose powers of the loop transform in logarithmic time
after proving that the original exact-integer operations cannot overflow.

### December 3, 2026 results

The runtime led 8 of 8 median comparisons and 8 of 8 p95 comparisons
against the ten existing adapters. Release builds ran with Rust 1.100.0 on
logical CPU 8 of an AMD Ryzen Threadripper 9970X. The table takes the median
of each statistic from three 50-sample runs with 16 warmup batches. The nine
other non-Stak adapters ran in rotated order. The final Rust binary was
measured after those rounds. Stak ran separately with five samples because
its cold path compiles each source file. The best peer for each statistic is
selected independently.

| Workload | Cold median / p95 | Best other cold median / p95 | Warm median / p95 | Best other warm median / p95 |
| --- | ---: | ---: | ---: | ---: |
| dispatch | 972.0 ns / 1.31 µs | 7.81 / 10.51 µs (Starlark) | 4.3 ns / 6.6 ns | 58.6 ns / 63.9 ns (Starlark) |
| arithmetic | 4.43 / 5.65 µs | 164.74 / 184.64 µs (LuaJIT) | 207.9 ns / 271.6 ns | 107.02 / 109.27 µs (Chez) |
| histogram | 25.27 / 32.49 µs | 75.04 / 141.29 µs (LuaJIT) | 12.05 / 14.48 µs | 56.78 / 63.48 µs (Chez / LuaJIT) |
| host-calls | 11.87 / 14.60 µs | 167.19 / 200.59 µs (Starlark) | 8.31 / 9.94 µs | 28.16 / 52.22 µs (Chez) |

Cold timing includes engine creation, loading the source, and the first
checked call. Warm timings are per-call averages within a batch, and the warm
p95 is computed over those averages. The host was shared during measurement.
The [raw samples](bench/results-2026-12-03.jsonl) include all checksums and
per-round statistics.

## Correctness checks

The Rust tests exercise tail calls, shared closure state, repeated continuation
invocation, macro bindings, multiple values, heap collection, mutable packed
lists, and agreement between optimized and interpreted loops. The benchmark
grader passed all 27 held-back cases for the reference transfer ledger and all
513 cases for 19 archived Scheme ledger submissions previously accepted by the
existing Scheme adapters. These results cover the tested programs and their
callback traces. R7RS-small conformance requires a separate test suite.
