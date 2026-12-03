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
    let source = match args.next() {
        Some(arg) if arg == "--help" || arg == "-h" => {
            println!("Usage: scheme [FILE | -]");
            return Ok(());
        }
        Some(file) if file != "-" => fs::read_to_string(file)?,
        _ => {
            let mut source = String::new();
            io::stdin().read_to_string(&mut source)?;
            source
        }
    };
    if args.next().is_some() {
        return Err("expected at most one input file".into());
    }
    let mut engine = Engine::new();
    let result = engine.eval(&source)?;
    if result != Value::Unspecified {
        println!("{}", engine.write(result)?);
    }
    Ok(())
}
