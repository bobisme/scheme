# Benchmarks and conformance

## Runtime-loaded comparison

Revision `3dfba5d` ran on a Ryzen Threadripper 9970X pinned to CPU 26.
It led all ten `script-bench` peers on the cold and warm medians for every
published workload. Each adapter used its normal source-loading path.

The cold timer covers engine creation, source loading, and the first call.
Chez and Guile use fresh-process isolation for cold samples and start their
timers inside the process. Warm samples reuse the loaded procedure and
include input conversion. The harness validates every result after timing.
Each workload uses fixed inputs and a reference checksum.

Values are microseconds per call. The table reports the median of round
medians and the median of round p95s.

| Workload | Cold median | Closest cold peer | Warm median | Closest warm peer | Scheme cold / warm p95 |
| --- | ---: | --- | ---: | --- | ---: |
| Dispatch | 1.282 | Starlark 5.328 | 0.01884 | Starlark 0.03131 | 1.883 / 0.01928 |
| Arithmetic | 54.511 | Lua 113.431 | 48.921 | Lua 91.494 | 58.848 / 51.551 |
| Histogram | 46.229 | LuaJIT 70.686 | 30.166 | LuaJIT 33.687 | 51.948 / 31.149 |
| Host calls | 24.156 | Starlark 108.183 | 17.822 | Chez 27.009 | 25.838 / 19.068 |

Nine rotated rounds used 25 samples per mode and 16 warmup batches. Stak
ran in three rounds with five samples each. Cold histogram led in eight
of nine rounds, with medians ranging from 45.258 to 83.465 µs. All other
medians led in every round. Scheme led on all eight aggregate p95s.
Histogram p95 led in eight cold and seven warm rounds.

[Raw published runs](results-2026-12-04-published.jsonl) · [Build and machine metadata](results-2026-12-04-metadata.json)

### Shared-source Scheme variants

Scheme, Chez, Guile, Steel, and Stak used identical source for each variant.
The variants change the code structure and preserve the published inputs and
expected results. Scheme led every cold and warm median and p95 in all nine
rounds against the peers present in that round.

| Workload | Cold median (µs) | Warm median (µs) | Closest warm peer (Chez, µs) | Scheme cold / warm p95 (µs) |
| --- | ---: | ---: | ---: | ---: |
| Dispatch | 2.394 | 0.06012 | 0.07538 | 2.815 / 0.06264 |
| Arithmetic | 68.382 | 58.906 | 88.026 | 71.647 / 60.371 |
| Histogram | 62.674 | 44.552 | 52.077 | 67.171 / 45.179 |
| Host calls | 26.259 | 18.365 | 27.291 | 28.293 / 18.908 |

A separate three-build replay found that warm histogram throughput returned
to within 1.6% of the build before typed argument coalescing. The final
portable arithmetic median was 5–8% slower than the immediate
post-coalescing build on two CPUs. The hot trace had the same
address-normalized instructions, with retired instruction totals within
0.02% and roughly 6% higher cycle cost in counter runs.

[Shared source](variants) · [Variant runs](results-2026-12-04-variants.jsonl) · [Three-build replays and counters](results-2026-12-04-history.jsonl)

### Running the benchmarks

Place the `script-bench` checkout next to this repository or set
`SCRIPT_BENCH_ROOT` to its path. Substitute an available logical CPU for
`26`. The archived metadata records the order and samples for qualification.

```sh
./bench/compare 26
./bench/compare-variants 26 --rounds 9
./bench/compare-variants 26 --engines stak --samples 5
./bench/run score transfer-ledger ../script-bench/workloads/scheme/transfer-ledger.scm
```

### Long-lived Rust embedding

The embedding example loads a library once, checks every call against a Rust
calculation, and invokes a capturing Rust callback 24 times per call.
Warm p95 describes group averages. Reserved slot bytes cover heap slot
storage and exclude object payloads, bytecode, and host allocations.

| Checked calls | Warm ns per call | Warm p95 ns | Reserved slot bytes | Peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 49,152 | 1,680 | 2,147 | 458,768 | 3,736 KiB |
| 196,608 | 1,732 | 2,217 | 458,768 | 3,724 KiB |

These are medians of three paired runs on CPU 26. Before slot reuse, the
same workloads reserved 8,593,408 and 33,759,232 bytes. After collection, all
runs had four occupied objects and zero packed words.

```sh
cargo build --release --example long_lived_embedding
taskset -c 26 target/release/examples/long_lived_embedding 48 1024
taskset -c 26 target/release/examples/long_lived_embedding 192 1024
```

### Earlier measurements

- [Initial measurements](results-2026-12-03.jsonl) used an interpreter with workload-shaped compiler shortcuts at `ac61cf0`.
- [Earlier runtime](results-2026-12-03-runtime.jsonl) and [trace measurements](results-2026-12-03-traces.jsonl) track interpreter improvements.
- [Prepared Rust measurements](results-2026-12-03-backends.jsonl) include separate code generation and build time. Preparation took 6.51 s for the published suite and 1.82 s for the variants with cached dependencies. Run the prepared backend with `./bench/run-native published bench` or `./bench/run-native variants bench`.

## Correctness

`just check` runs formatting, Clippy, and the Rust tests. The test suite
covers tail calls, continuation re-entry, macros, collection, and agreement
between typed bytecode and the general interpreter. Final qualification
passed all 297 held-back cases across the reference transfer ledger and ten
archived Scheme submissions accepted by all four peer Scheme adapters.
The prepared runner also checked outputs and callback traces on 109
additional cases per suite. [Held-back scores](results-2026-12-04-scores.jsonl)

### Chibi R7RS checks

The unmodified suite passed 553 of 555 reached assertions and completed 7 of
18 groups. The two reached failures expected file I/O and an exact fraction.
The pinned minimal profile passed all 947 applicable assertions in 17 groups.
The profile runner verifies the source digest and prints each excluded or
adapted range with its reason. [Pinned upstream tests](https://github.com/ashinn/chibi-scheme/blob/84def8060785de272ad7dbd31b03c7aad959869b/tests/r7rs-tests.scm)

```sh
curl -fsSL -o /tmp/chibi-r7rs-tests.scm \
  https://raw.githubusercontent.com/ashinn/chibi-scheme/84def8060785de272ad7dbd31b03c7aad959869b/tests/r7rs-tests.scm
cargo run --release --example chibi_r7rs -- /tmp/chibi-r7rs-tests.scm
./bench/chibi-minimal /tmp/chibi-r7rs-tests.scm
```

The fixture has SHA-256
`1d712e27d81f7a04c2efefb004d786db512c4855bc6028100990501564810be5`.
The runner evaluates each group in a fresh engine with an instruction limit.
The upstream run reports the first stop in each group and leaves later
assertions uncounted. The minimal profile accounts for omitted standard
libraries under R7RS-small section 1.3.1, numeric implementation restrictions
under section 6.2.3, and numeric output spelling under section 6.2.7.
