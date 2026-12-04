# Embedding Scheme

Start with the callback example in the [README](../README.md#quick-start).
For a program with imports and macros, run the [library example](../examples/library_embedding.rs).

```sh
cargo run --release --example library_embedding
```

## Calling procedures

Each `Engine` owns its environment, heap, and bytecode. Load source with
`Engine::eval`, resolve a procedure with `Engine::procedure`, and invoke it
with `Engine::call` or a typed entry point such as `Engine::call_i32_list`.
Use `Engine::register` for Rust closures that accept Scheme values.
A resolved procedure handle keeps calling the original procedure after
the Scheme name is rebound.

Heap values and procedures belong to their originating engine. Pass any
handles retained by Rust to `Engine::collect` as roots. Typed list calls
usually reclaim temporary inputs and allocations when they return.
Allocations that may have escaped through mutation or a host callback
are retained until collection. Bytecode and interned symbols live for the
lifetime of the engine.

`Engine::set_instruction_limit` sets a per-entry VM instruction budget,
including library initializers, Scheme hooks, and exception handlers.
Exhaustion returns an error to Rust and clears the active dynamic context.
Individual primitives and host callbacks each run within one dispatch.

## Diagnosing invalid scripts

Use `Engine::eval_named` with a filename or a display name. The returned
`Error` has a `kind()`, a `message()`, and an optional `source_name()` and
`location()`. Reader errors carry a zero-based UTF-8 byte offset and one-based
line and character column. An error in included source identifies that
source. The CLI prints the same diagnostic to stderr and exits with status 1.

### Check source before running it

`scheme check` uses the same reader as evaluation. In Rust, call
`scheme::check_syntax` to check reader syntax without creating an engine.
Use evaluation and behavior tests to check bindings, types, and outputs.

```sh
scheme check --format json script.scm
cat script.scm | scheme check --format json -
```

Valid reader syntax exits 0 and prints `valid: true` in the JSON result on
stdout. A reader error exits 1 and prints one JSON diagnostic on stderr.
An input error exits 2. Each diagnostic has a stable `code`, a `source`, and
a `message`. Reader locations include `byte_offset`, `line`, and `column`.
An unclosed form reports its opener and where input ended, along with
`expected_closer` and short excerpts. Use those positions to inspect the
intended nesting, then run the script's behavior checks.

## Source and I/O

Place library declarations and imports before program expressions. Imports
initialize libraries on first use. A missing dependency can be registered
before retrying an import. An initializer that raises an error keeps its
prior effects and records the error in that engine.

Register named source with `Engine::register_include_source` or supply it
through `Engine::set_source_resolver`. The resolver can provide include text
and `define-library` forms. `cond-expand` can test library availability
before initialization.

The default ports provide empty text input and independent text buffers
for output and errors. Use `get-output-string` or `get-output-bytevector`
on the corresponding memory output port. `(scheme read)` and `(scheme write)`
support cyclic datums. `write-shared` also preserves shared pairs and vectors.

## Numeric profile

Exact integers are checked signed 64-bit values. Inexact reals are binary64.
Division with a fractional result and plain fractional literals produce
inexact reals. Explicit exact fractions, complex literal notation, and
out-of-range exact values raise an implementation restriction. See
[section 6.2.3 of R7RS-small](https://standards.scheme.org/corrected-r7rs/r7rs-Z-H-8.html).

The reader uses Unicode 17.0 case folding for unquoted identifiers under
`#!fold-case`. The folding data is distributed under the
[Unicode license](../LICENSE-UNICODE).

## Compiling a script to Rust

The optional emitter targets a smaller Scheme profile for scripts known at
build time. It handles first-order, fixed-arity procedures, integer and
boolean operations, immutable integer lists, per-call mutable vectors, and
typed host callbacks. Self tail calls and named lets become Rust loops.

```sh
cargo run --release --bin scheme-emit-rust -- program.scm run host-step > program.rs
```

Include the generated module in your host and call its `run` function with
`scheme::native::Value` arguments and the host functions in emitter order.
A build script can use `scheme::native::emit_rust` to generate the module in
`OUT_DIR`. Use `Engine` for runtime-loaded scripts and features such as
closures and continuations.
