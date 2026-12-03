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

For the runtime-loaded engine, eligible loops can specialize to compact
bytecode after checking their argument and capture types. The typed executor
uses unboxed integers, combines adjacent instructions, and executes every
loop iteration. A small integer vector can use a compact buffer when the loop
cannot expose its intermediate representation. Writes are copied back even
when a later operation raises an error. The general VM handles unsupported
types, closures with mutable state, and calls with an instruction limit.

## Compiling to Rust

For scripts known at build time, the native emitter produces a Rust module
that links against the same crate. Each source operation is emitted as
ordinary safe Rust. Self tail calls and named lets lower to Rust loops.

```sh
cargo run --release --bin scheme-emit-rust -- program.scm run host-step > program.rs
```

Include the generated file in a Rust module and call its `run` function
with `scheme::native::Value` arguments and the host functions in the
order supplied to the emitter. A build script can call
`scheme::native::emit_rust` and write the module into `OUT_DIR`.

The native subset supports first-order, fixed-arity procedures, integer and
boolean operations, immutable integer list arguments, per-call mutable
vectors, and typed host callbacks. It rejects unsupported forms and mutual
recursion during emission. Vectors live within the invocation. Use the
bytecode engine for runtime-loaded source and features such as closures or
continuations.

## Benchmarks

The adapter builds against the adjacent `script-bench` crate. Both backends
use its workload inputs, host callbacks, checksums, and timing harness.
`SCRIPT_BENCH_ROOT` can point to another checkout.

```sh
./bench/compare 8
./bench/compare-variants 8
taskset -c 8 ./bench/run-native published bench --samples 25 --warmup-batches 16
taskset -c 8 ./bench/run-native variants bench --samples 25 --warmup-batches 16
./bench/run score transfer-ledger ../script-bench/workloads/scheme/transfer-ledger.scm
```

The [portable variants](bench/variants) change the code structure while preserving
the inputs and expected outputs of the published suite. Every Scheme adapter
gets the same variant source through a temporary copy of the harness. The other
languages use their published sources.

The published cold measurement includes runtime creation, source loading and
the first checked call. Native preparation includes source-to-Rust emission
and the Rust build, and is reported separately in seconds. Its first call
runs prepared code and has its own JSON field. Warm figures include conversion
of the input data and the checked call. Both Rust adapters copy integer list
inputs into their runtime representations on each call.

The [archived comparison](bench/results-2026-12-03.jsonl) measured an earlier
interpreter with workload-shaped compiler shortcuts at commit `ac61cf0`.
The current bytecode compiler uses direct register operands, shared exact
arithmetic, capture analysis, same-closure tail dispatch, and a register loop
for common instructions.

### Runtime-loaded comparison

The harness passed source text to each engine. Cold timings include engine
creation, source loading, and the first checked call. Warm timings reuse the
loaded procedure. The release builds ran on logical CPU 8 of an AMD Ryzen
Threadripper 9970X using Rust 1.100.0. Each value is the median of three rounds,
with 25 samples and 16 warmup batches per round. Stak used one round of five
samples. The published rounds rotated engine order. Some rounds had substantial
host contention, visible in the raw samples.

**Published workloads.** The previous runtime was commit `6b4e09f`. The fastest
peer column considers all ten other adapters.

| Workload | Previous warm | Current warm | Speedup | Fastest peer warm |
| --- | ---: | ---: | ---: | ---: |
| dispatch | 31.2 ns | **19.8 ns** | 1.58× | 32.4 ns (Starlark) |
| arithmetic | 371.09 µs | 156.92 µs | 2.36× | 101.92 µs (Chez) |
| histogram | 260.32 µs | 76.67 µs | 3.40× | 34.35 µs (LuaJIT) |
| host-calls | 88.98 µs | 34.07 µs | 2.61× | 26.89 µs (Chez) |

The current runtime led warm dispatch at both the median and p95. It also
led cold dispatch (1.11 µs) and cold host calls (40.64 µs). Lua 5.4 led cold
arithmetic (137.01 µs versus 158.30 µs), and LuaJIT led cold histogram
(72.46 µs versus 91.61 µs).

**Portable Scheme variants.** Each adapter used the same Scheme source.
The Rust rounds were rerun after the peer rounds with the final VM.

| Workload | Current warm | Fastest peer warm |
| --- | ---: | ---: |
| dispatch | **65.1 ns** | 110.8 ns (Chez) |
| arithmetic | 201.74 µs | 92.72 µs (Chez) |
| histogram | 132.62 µs | 82.56 µs (Chez) |
| host-calls | **34.74 µs** | 43.25 µs (Chez) |

The current runtime led all four cold medians among these Scheme adapters.
[Raw runtime measurements](bench/results-2026-12-03-runtime.jsonl) include
all samples, checksums, and per-round summaries.

### Earlier prepared Rust comparison

Release binaries ran on logical CPU 8 of an AMD Ryzen Threadripper 9970X
using Rust 1.100.0. The tables show medians of three rotated rounds with 25
samples and 16 warmup batches per round. Stak ran once with five samples.
Prepared Rust ran in the published rotation and after the portable peer rounds.
Preparing all four programs took 6.51 s for the published suite and
1.82 s for the variants with cached dependencies. Preparation is
reported separately from the timings below.

**Published workloads.** Compared against all ten existing adapters.

| Workload | Bytecode warm | Prepared Rust warm | Fastest peer warm | Prepared speedup |
| --- | ---: | ---: | ---: | ---: |
| dispatch | 39.5 ns | 3.9 ns | 32.6 ns (Starlark) | 8.38× |
| arithmetic | 429.51 µs | 70.05 µs | 96.92 µs (Lua 5.4) | 1.38× |
| histogram | 291.79 µs | 22.52 µs | 56.11 µs (LuaJIT) | 2.49× |
| host-calls | 98.53 µs | 7.86 µs | 34.95 µs (Guile) | 4.45× |

The bytecode engine led the published cold dispatch and host-call medians.
The prepared backend led the four warm medians and warm p95 comparisons.

**Portable Scheme variants.** Compared against Chez, Guile, and Steel using
the same Scheme source for every implementation.

| Workload | Bytecode warm | Prepared Rust warm | Fastest peer warm | Prepared speedup |
| --- | ---: | ---: | ---: | ---: |
| dispatch | 74.1 ns | 5.4 ns | 101.4 ns (Chez) | 18.62× |
| arithmetic | 629.78 µs | 59.83 µs | 90.88 µs (Chez) | 1.52× |
| histogram | 399.91 µs | 21.09 µs | 56.11 µs (Chez) | 2.66× |
| host-calls | 132.56 µs | 11.06 µs | 35.06 µs (Guile) | 3.17× |

Prepared Rust also led the four warm p95 comparisons on these variants.

[Raw measurements](bench/results-2026-12-03-backends.jsonl) include cold
source-load timing, warm p95, per-sample values, and separately labeled
prepared first calls and build time.

## Correctness checks

The Rust tests exercise tail calls, shared closure state, repeated continuation
invocation, macro bindings, multiple values, heap collection, mutable packed
lists, and agreement between optimized and interpreted loops. They also check
flonum fallback and that overflow or an invalid vector index preserves effects
already performed by typed bytecode. The benchmark
grader passed all 27 held-back cases for the reference transfer ledger and all
513 cases for 19 archived Scheme ledger submissions previously accepted by the
existing Scheme adapters. Before timing, the prepared runner compared outputs
and callback traces against the bytecode engine on 109 additional cases per
suite. R7RS-small conformance requires a separate test suite.
