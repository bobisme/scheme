# Scheme

A fast, embeddable Scheme runtime in safe Rust with zero Cargo dependencies.
It implements a minimal R7RS-small profile and loads source at runtime.

## Quick start

Add the library to your Rust project.

```sh
cargo add scheme --git https://github.com/bobisme/scheme
```

```rust
use scheme::Engine;

fn main() -> scheme::Result<()> {
    let mut vm = Engine::new();
    vm.register_i32("host-add", |a, b| a + b);
    let result = vm.eval("(host-add 20 22)")?;
    assert_eq!(result.as_integer()?, 42);
    Ok(())
}
```

From this checkout, run a file or pipe an expression into the CLI.

```sh
cargo run --release -- program.scm
printf '(+ 20 22)\n' | cargo run --release -- -
cargo run --release -- check --format json program.scm
```

[Embedding guide](docs/embedding.md) · [Library and callback example](examples/library_embedding.rs)

## What it supports

- All 238 exports of `(scheme base)`, plus `(scheme case-lambda)`, `(scheme cxr)`, `(scheme read)`, and `(scheme write)`.
- Proper tail calls, hygienic `syntax-rules` macros, continuations, records, and libraries. Numbers use signed 64-bit exact integers and binary64 inexact reals.
- Memory-backed ports and host-supplied library source. Filesystem and network access require explicit Rust host code.

[Numeric profile](docs/embedding.md#numeric-profile) · [Conformance checks](bench/README.md#correctness)

## Performance

Scheme had the lowest cold and warm median on all four published
`script-bench` workloads against ten peers on a Ryzen Threadripper 9970X.
Each engine loaded source through its normal runtime path.

| Workload | Scheme warm median | Closest warm peer |
| --- | ---: | --- |
| Dispatch | 18.8 ns | Starlark · 31.3 ns |
| Arithmetic | 48.9 µs | Lua · 91.5 µs |
| Histogram | 30.2 µs | LuaJIT · 33.7 µs |
| Host calls | 17.8 µs | Chez · 27.0 µs |

[Cold timings, p95, shared-source runs, and raw data](bench/README.md)

## License

The Scheme implementation is available under either license, at your choice.
[MIT](LICENCE-MIT) · [Apache License 2.0](LICENCE-APACHE)

The bundled Unicode case-folding data uses the [Unicode License v3](LICENSE-UNICODE).
