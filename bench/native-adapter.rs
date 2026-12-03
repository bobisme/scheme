#![forbid(unsafe_code)]

use anyhow::{Result, bail};
use scheme::native::{Host, Value};
use script_bench::{Engine, Items, ScriptCall, host_step};

macro_rules! programs {
    ($($module:ident => $name:literal),+ $(,)?) => {
        $(
            mod $module {
                include!(concat!(env!("SCHEME_NATIVE_GENERATED"), "/", $name, ".rs"));
                pub const SOURCE: &str =
                    include_str!(concat!(env!("SCHEME_NATIVE_SOURCE"), "/", $name, ".scm"));
            }
        )+

        fn lookup(source: &str) -> Option<Program> {
            $(if source == $module::SOURCE { return Some($module::run); })+
            None
        }

        fn sources(name: &str) -> &'static str {
            match name {
                $($name => $module::SOURCE,)+
                _ => unreachable!("unknown workload"),
            }
        }
    };
}

programs! {
    dispatch => "dispatch", arithmetic => "arithmetic",
    histogram => "histogram", host_calls => "host-calls",
}

type Program = for<'a> fn(&[Value<'a>], &[Host]) -> scheme::Result<Value<'a>>;

fn verify() -> Result<()> {
    use std::cell::RefCell;

    thread_local! {
        static TRACE: RefCell<Vec<(i32, i32)>> = const { RefCell::new(Vec::new()) };
    }

    fn traced_host(a: i32, b: i32) -> i32 {
        TRACE.with_borrow_mut(|trace| trace.push((a, b)));
        host_step(a, b)
    }

    let items: Vec<_> = (0..257).map(|i| (i * i * 13) % 313 - 160).collect();
    let lists: [&[i32]; 4] = [&[], &[i32::MIN, i32::MAX], &[-4, -1, 8, 8], &items];
    let mut cases = 0;
    for name in ["dispatch", "arithmetic", "histogram", "host-calls"] {
        let source = sources(name);
        let native = lookup(source).unwrap();
        let mut vm = scheme::Engine::new();
        vm.register_i32("host-step", traced_host);
        vm.eval(source)?;
        let run = vm.procedure("run")?;
        for n in [0, 1, 2, 7, 16, 81, 257] {
            for &list in &lists {
                if n == 0 && name == "histogram" && !list.is_empty() {
                    continue;
                }
                let interpreted = vm.call_i32_list(run, n, list)?;
                let expected_trace = TRACE.with_borrow_mut(std::mem::take);
                let prepared = native(
                    &[Value::Integer(n.into()), Value::List(list)],
                    &[traced_host],
                )?
                .integer()?;
                let trace = TRACE.with_borrow_mut(std::mem::take);
                anyhow::ensure!(
                    prepared == interpreted && trace == expected_trace,
                    "compiled and interpreted {name} differ for n={n} and {} items",
                    list.len(),
                );
                cases += 1;
            }
        }
    }
    eprintln!("Verified {cases} prepared/interpreted cases with callback traces");
    Ok(())
}

struct PreparedAdapter;

impl Engine for PreparedAdapter {
    const ID: &'static str = "rust-scheme-native-prepared";
    const NAME: &'static str = "Scheme";
    const RUNTIME: &'static str = "Rust Scheme AOT (compiler and Rust build excluded)";
    const ENTRY: &'static str = "Define a first-order fixed-arity run procedure.";
    const CALLBACK: &'static str = "(host-step item index)";

    fn workload(name: &str) -> &'static str {
        sources(name)
    }

    fn with_script<T>(
        source: &str,
        events: bool,
        run: impl FnOnce(&mut ScriptCall<'_>) -> Result<T>,
    ) -> Result<T> {
        if events {
            bail!("prepared benchmark accepts integer list workloads");
        }
        let Some(program) = lookup(source) else {
            bail!("prepare the source with scheme-emit-rust before benchmarking");
        };
        let mut storage: Vec<i32> = Vec::new();
        let hosts: [Host; 1] = [host_step];
        run(&mut |input| {
            let Items::Integers(items) = &input.items else {
                bail!("expected integer input");
            };
            storage.clear();
            storage.extend_from_slice(items);
            let list = Value::List(std::hint::black_box(storage.as_slice()));
            let value = program(&[Value::Integer(i64::from(input.n)), list], &hosts)?;
            Ok(i32::try_from(value.integer()?)?)
        })
    }
}

fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--verify")
    {
        return verify();
    }
    script_bench::run::<PreparedAdapter>()
}
