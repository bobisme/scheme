#![forbid(unsafe_code)]

use std::{
    env, fs,
    io::{self, Read},
    process::ExitCode,
};

use scheme::{Engine, Value};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("scheme: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let (source, name) = match args.next() {
        Some(arg) if arg == "--help" || arg == "-h" => {
            println!("Usage: scheme [FILE | -]");
            return Ok(());
        }
        Some(file) if file != "-" => {
            let source = fs::read_to_string(&file)
                .map_err(|error| format!("{}: {error}", file.to_string_lossy()))?;
            (source, file)
        }
        _ => {
            let mut source = String::new();
            io::stdin().read_to_string(&mut source)?;
            (source, "<stdin>".into())
        }
    };
    if args.next().is_some() {
        return Err("expected at most one input file".into());
    }
    let mut engine = Engine::new();
    let result = engine.eval_named(&name.to_string_lossy(), &source)?;
    if result != Value::Unspecified {
        println!("{}", engine.write(result)?);
    }
    Ok(())
}
