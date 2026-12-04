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
cargo run --example library_embedding
just check
```

The embedding example loads two `define-library` declarations from source
through `Engine::eval`. A program imports the exported procedure and passes
it a Rust callback. Libraries keep their own bindings. Imports and re-exports
share the original binding, including for mutable variables and macros.
Imports support `only`, `except`, `prefix`, and `rename`.

Put library declarations and imports before program expressions. A declared
library initializes on its first import in an engine. Import resolution can
be retried after a missing dependency is registered. If the initializer raises
an error, the engine remembers the error and preserves effects already performed.
The instruction limit covers all initializers and the program body in one
`Engine::eval` call.

`Engine::register_include_source` supplies named text for `include`,
`include-ci`, and `include-library-declarations`. Embedders can also use
`Engine::set_source_resolver` to supply missing includes or a matching
`define-library` form for a library name. The default engine resolves these
names from supplied source in memory. `cond-expand` tests library availability
without running the library initializer.

## Language coverage

The current runtime implements an R7RS-small subset. It includes lexical
closures, proper tail calls for supported tail positions, mutable pairs and
vectors, bytevectors, generative records, fixed-width exact integers, flonums,
quasiquotation, multiple values, and first-class continuations. Saved
continuations restore `dynamic-wind`
extents, `parameterize` bindings, and `with-exception-handler` scopes. Scheme
exceptions can be raised with `raise`, `raise-continuable`, or `error` and
handled with `guard`. Hygienic `syntax-rules` transformers support nested
ellipses, `let-syntax`, `letrec-syntax`, and internal `define-syntax`.
Use `syntax-error` to report invalid forms during expansion. `do` uses tail
calls to iterate with fresh bindings. Libraries can import and export
top-level macros.
The initial embedding environment exposes the base bindings. `(scheme cxr)`
provides all three- and four-level composite pair accessors.
`(scheme case-lambda)` provides arity-based procedure clauses with fixed and
rest arguments.
Bytevectors support immutable `#u8` literals, mutable copies, and UTF-8
conversion. `make-bytevector` fills with zero when the fill byte is omitted.
Lists support shallow copies of proper and improper lists, indexed mutation,
and membership and association searches with Scheme comparators.
String indexes count Unicode characters. String and vector copy operations
support overlapping source and destination ranges. The map and for-each
families accept multiple input sequences and stop at the shortest input.

Text and binary memory ports work with `parameterize` and `call-with-port`.
Each engine starts with an empty textual input port and independent buffered
textual output and error ports. Retrieve buffered output with
`get-output-string` or `get-output-bytevector`. The `(scheme read)` and
`(scheme write)` libraries preserve cyclic data through datum labels.
`write-shared` also preserves sharing of acyclic pairs and vectors.
`write-simple` reports an error for cycles. The default engine has no
file operations. Its `(scheme base)`
provides `file-error?`, which returns `#f` for the conditions it generates.
Malformed datum input through `read` produces a condition recognized by
`read-error?`.
Source loading and `read` share reader directives, character names, and
string escapes. `#!fold-case` uses Unicode 17.0 case folding for unquoted
identifiers. The folding data is covered by [the Unicode license](LICENSE-UNICODE).

The minimal profile provides all 238 exports of `(scheme base)`, along with
`(scheme case-lambda)`, `(scheme cxr)`, `(scheme read)`, and `(scheme write)`.
The numeric profile uses checked 64-bit exact integers and binary64 inexact
reals. Division returns an inexact real when its exact result is fractional.
Plain fractional literals also read as inexact. An
explicit exact fractional literal, an exact conversion of a fractional
real, complex literal notation, and an out-of-range exact integer report
an implementation restriction. This follows the numeric implementation
restrictions in section 6.2.3 of the [R7RS-small report](https://standards.scheme.org/corrected-r7rs/r7rs-Z-H-8.html).

Code and interned symbols remain resident for the life of the engine.
An optional instruction limit bounds VM dispatches per entry.
The budget includes Scheme hooks and handlers. Exhaustion reports an error
to Rust and discards the active dynamic context. Individual primitives and
host callbacks run within a single dispatch.

For the runtime-loaded engine, eligible loops can specialize to compact
bytecode after checking their argument and capture types. The typed executor
uses unboxed integers, combines adjacent instructions, and executes every
loop iteration. Short straight-line traces use unrolled dispatch, with a
conditional exit on either branch edge. A small integer vector can use a
compact buffer when the loop cannot expose its intermediate representation.
Writes are copied back even when a later operation raises an error. The
general VM handles unsupported types, closures with mutable state, and calls
with an instruction limit.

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

### Long-lived Rust embedding

```sh
cargo build --release --example long_lived_embedding
taskset -c 26 target/release/examples/long_lived_embedding 48 1024
taskset -c 26 target/release/examples/long_lived_embedding 192 1024
```

The example loads and imports a source library once and checks each call
against a Rust calculation. Scheme retains four counters, and each call
converts a Rust slice and invokes a capturing Rust callback 24 times.
The reported median and p95 describe group averages that include input
conversion and the checked call. Source loading and collection are timed
separately. Heap snapshots count occupied object slots, packed words, and
reserved backing storage for the heap slots. Reserved storage excludes object
payloads, bytecode, and host allocations.
The packed-list arena clears when collection finds no reachable packed value.

On a Ryzen Threadripper 9970X pinned to CPU 26, three paired runs at each
length measured the following median results after adding slot reuse.

| Checked calls | Warm ns per call | Warm p95 ns | Reserved slot bytes | Process peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 49,152 | 1,680 | 2,147 | 458,768 | 3,736 KiB |
| 196,608 | 1,732 | 2,217 | 458,768 | 3,724 KiB |

The equivalent runs before slot reuse reserved 8,593,408 and 33,759,232
bytes respectively. All runs returned to four occupied objects and zero
packed words after the final collection.

### Script-bench comparison

The adapter builds against the adjacent `script-bench` crate. Both backends
use its workload inputs, host callbacks, checksums, and timing harness.
`SCRIPT_BENCH_ROOT` can point to another checkout.

#### Runtime-loaded qualification

On a Ryzen Threadripper 9970X pinned to CPU 26, revision `3dfba5d` led all ten
peer adapters on cold and warm medians for every published workload. The
unmodified harness checked every workload's result. Each adapter loaded
source through its ordinary execution path. The Chez and Guile adapters use
process isolation for cold calls.

The table reports the median of the round medians in microseconds per call.
The p95 column gives this engine's median round p95 for cold and warm calls.

| Workload | Cold median | Closest cold peer | Warm median | Closest warm peer | Cold / warm p95 |
| --- | ---: | --- | ---: | --- | ---: |
| Dispatch | 1.282 | Starlark 5.328 | 0.01884 | Starlark 0.03131 | 1.883 / 0.01928 |
| Arithmetic | 54.511 | Lua 113.431 | 48.921 | Lua 91.494 | 58.848 / 51.551 |
| Histogram | 46.229 | LuaJIT 70.686 | 30.166 | LuaJIT 33.687 | 51.948 / 31.149 |
| Host calls | 24.156 | Starlark 108.183 | 17.822 | Chez 27.009 | 25.838 / 19.068 |

The comparison used nine rotated rounds with 25 samples per mode and workload
and 16 warmup batches. Stak ran in three of those rounds with five samples each.
The cold histogram median ranged from 45.258 to 83.465 µs and led in eight of
nine rounds. The other published median comparisons led in all nine rounds.
Scheme also led on all eight median round p95 comparisons. Histogram p95
led in eight cold rounds and seven warm rounds. The raw records include
individual sample times and runtime versions.
[Raw published runs](bench/results-2026-12-04-published.jsonl) ·
[Build and machine metadata](bench/results-2026-12-04-metadata.json)

#### Shared-source Scheme variants

The portable variants change the code structure while preserving the published
inputs and expected outputs. Scheme, Chez, Guile, Steel, and Stak ran the same
source through their ordinary loaders using the published round schedule.
Scheme led every cold and warm median and p95 in all nine rounds against the
peers present in each round. The table uses microseconds per call.

| Workload | Cold median | Warm median | Closest warm peer (Chez) | Cold / warm p95 |
| --- | ---: | ---: | ---: | ---: |
| Dispatch | 2.394 | 0.06012 | 0.07538 | 2.815 / 0.06264 |
| Arithmetic | 68.382 | 58.906 | 88.026 | 71.647 / 60.371 |
| Histogram | 62.674 | 44.552 | 52.077 | 67.171 / 45.179 |
| Host calls | 26.259 | 18.365 | 27.291 | 28.293 / 18.908 |

In a histogram-only replay, the warm medians were 44.651 µs before typed
argument coalescing, 44.102 µs immediately after, and 44.682 µs in the final
build. A separate replay of all four variants put the final warm histogram
within 1.6% of the pre-coalescing build on CPUs 26 and 28. The same replay
measured final warm arithmetic at 64.420 and 66.688 µs, respectively, about
5–8% slower than the immediate post-coalescing build. Cycle profiles located
about 98% of arithmetic samples in the same typed trace function. Its
address-normalized instructions matched, the function moved in the binary,
and retired instruction totals were within 0.02%. The measured cycle cost
still rose by about 6% in the counter runs.
[Variant runs](bench/results-2026-12-04-variants.jsonl) ·
[Three-build replays and counters](bench/results-2026-12-04-history.jsonl) ·
[Shared sources](bench/variants)

Run the comparisons locally with your chosen logical CPU. The archived files
record each round and sample count from the qualification run.

```sh
./bench/compare 26
./bench/compare-variants 26 --rounds 9
./bench/compare-variants 26 --engines stak --samples 5
./bench/run score transfer-ledger ../script-bench/workloads/scheme/transfer-ledger.scm
```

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
samples. Both suites rotated engine order. Some rounds had substantial host
contention, visible in the raw samples.

**Published workloads.** The previous runtime was commit `b34594e`. The fastest
peer column considers all ten other adapters.

| Workload | Previous warm | Current warm | Fastest peer warm | Current cold |
| --- | ---: | ---: | ---: | ---: |
| dispatch | 18.4 ns | **19.1 ns** | 56.3 ns (Starlark) | 1.14 µs |
| arithmetic | 134.25 µs | **50.89 µs** | 95.26 µs (Chez) | 56.19 µs |
| histogram | 77.57 µs | **30.95 µs** | 53.27 µs (Chez) | 47.62 µs |
| host-calls | 35.03 µs | **18.80 µs** | 27.23 µs (Chez) | 25.64 µs |

The current runtime led the ten peers on all four cold medians, warm medians,
and warm p95 figures. Its warm dispatch median was 0.7 ns slower than the
previous Scheme runtime. The release benchmark executable grew from 2.10 MB
to 2.41 MB with inlining and trace unrolling.

The five-round published follow-up measured histogram at 31.48 µs versus
34.12 µs for LuaJIT and 51.75 µs for Chez. LuaJIT was slightly faster in two
individual rounds. The follow-up also repeated the dispatch, arithmetic,
and host-call wins against the leading peers.

**Portable Scheme variants.** Each adapter used the same Scheme source.

| Workload | Previous warm | Current warm | Fastest peer warm |
| --- | ---: | ---: | ---: |
| dispatch | 64.7 ns | **66.7 ns** | 110.2 ns (Chez) |
| arithmetic | 186.68 µs | **67.83 µs** | 91.15 µs (Chez) |
| histogram | 124.19 µs | **51.47 µs** | 56.26 µs (Chez) |
| host-calls | 36.11 µs | **20.96 µs** | 29.70 µs (Chez) |

The current runtime led all three Scheme peers on the four cold medians, warm
medians, and warm p95 figures. It also led Chez in each of the five head-to-head
rounds for variant histogram and arithmetic.

The raw reports include individual samples, checksums, and the head-to-head
rounds. [Trace measurements](bench/results-2026-12-03-traces.jsonl) ·
[Earlier runtime measurements](bench/results-2026-12-03-runtime.jsonl)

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

```sh
taskset -c 26 ./bench/run-native published bench --samples 25 --warmup-batches 16
taskset -c 26 ./bench/run-native variants bench --samples 25 --warmup-batches 16
```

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
already performed by typed bytecode. Final qualification passed all 297
held-back cases across the reference transfer ledger and ten archived Scheme
submissions. All four peer Scheme adapters had previously accepted those ten
submissions. An earlier run passed 513 held-back cases for 19 archived
submissions. The prepared runner also compared outputs and callback traces
against the bytecode engine on 109 additional cases per suite.
[Final held-back scores](bench/results-2026-12-04-scores.jsonl)

### Chibi R7RS checks

Run the upstream test groups from Chibi commit
`84def8060785de272ad7dbd31b03c7aad959869b`.

```sh
curl -fsSL -o /tmp/chibi-r7rs-tests.scm \
  https://raw.githubusercontent.com/ashinn/chibi-scheme/84def8060785de272ad7dbd31b03c7aad959869b/tests/r7rs-tests.scm
cargo run --release --example chibi_r7rs -- /tmp/chibi-r7rs-tests.scm
./bench/chibi-minimal /tmp/chibi-r7rs-tests.scm
```

The upstream file has SHA-256
`1d712e27d81f7a04c2efefb004d786db512c4855bc6028100990501564810be5`.
The runner evaluates each group body from source in a fresh engine with an
instruction limit. It supplies a small assertion library in the embedding
environment, uses `equal?` for comparisons, and runs error assertions with
Scheme exception handlers. The upstream run reports the first stop in each
group and leaves later assertions uncounted.

The unmodified suite passed 553 of 555 reached assertions across 7 complete
groups out of 18. The two reached failures expected a file operation and an
exact fractional representation. The pinned minimal profile ran 947
assertions across all 17 applicable groups and passed all of them. The profile
command verifies the upstream digest and prints each excluded or adapted
source range before execution. It accounts for omitted standard libraries
under section 1.3.1, numeric restrictions under section 6.2.3, and permitted
numeric output spelling under section 6.2.7.
[Upstream tests](https://github.com/ashinn/chibi-scheme/blob/84def8060785de272ad7dbd31b03c7aad959869b/tests/r7rs-tests.scm)
