#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use scheme::Engine as Scheme;
use script_bench::{Engine, Items, ScriptCall, host_audit, host_authorize, host_step};

struct Adapter;

impl Engine for Adapter {
    const ID: &'static str = "rust-scheme";
    const NAME: &'static str = "Scheme";
    const RUNTIME: &'static str = "Rust Scheme 0.1.0";
    const ENTRY: &'static str = "Define (run n items). The host passes a Scheme list.";
    const CALLBACK: &'static str = "(host-step item index)";

    fn workload(name: &str) -> &'static str {
        match name {
            "dispatch" => include_str!(concat!(
                env!("SCRIPT_BENCH_ROOT"),
                "/workloads/scheme/dispatch.scm"
            )),
            "arithmetic" => include_str!(concat!(
                env!("SCRIPT_BENCH_ROOT"),
                "/workloads/scheme/arithmetic.scm"
            )),
            "histogram" => include_str!(concat!(
                env!("SCRIPT_BENCH_ROOT"),
                "/workloads/scheme/histogram.scm"
            )),
            "host-calls" => include_str!(concat!(
                env!("SCRIPT_BENCH_ROOT"),
                "/workloads/scheme/host-calls.scm"
            )),
            _ => unreachable!("unknown workload"),
        }
    }

    fn with_script<T>(
        source: &str,
        events: bool,
        run: impl FnOnce(&mut ScriptCall<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut engine = Scheme::new();
        engine.register_i32("host-step", host_step);
        if events {
            engine.register_i32("host-authorize", host_authorize);
            engine.register_i32("host-audit", host_audit);
        }
        engine.eval(source)?;
        let entry = engine.procedure("run")?;
        run(&mut |input| {
            let value = match &input.items {
                Items::Integers(items) => engine.call_i32_list(entry, input.n, items)?,
                Items::Events(events) => engine.call_i32_events(entry, input.n, events)?,
            };
            ensure!(i32::try_from(value).is_ok(), "expected a 32-bit integer");
            Ok(value as i32)
        })
    }
}

fn main() -> Result<()> {
    script_bench::run::<Adapter>()
}
