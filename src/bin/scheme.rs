#![forbid(unsafe_code)]

use std::{
    borrow::Cow,
    env,
    ffi::OsStr,
    fs,
    io::{self, Read},
    process::ExitCode,
};

use scheme::{Engine, Value};

#[path = "scheme/check.rs"]
mod check;

fn main() -> ExitCode {
    match run() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("scheme: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let file = match args.next() {
        Some(arg) if arg == "--help" || arg == "-h" => {
            println!(
                "Run Scheme source or check reader syntax.\n\n\
                 Usage: scheme [FILE | -]\n       scheme check [--format <text|json>] [FILE | -]\n\n\
                 Use '-' or omit FILE to read from stdin. See 'scheme check --help' for diagnostics."
            );
            return Ok(ExitCode::SUCCESS);
        }
        Some(arg) if arg == "check" => return check::run(args),
        Some(arg) if arg == "--" => args.next(),
        file => file,
    };
    if args.next().is_some() {
        return Err("expected at most one input file".into());
    }
    let file = file.as_deref().filter(|name| *name != "-");
    let name = source_name(file);
    let source = read_source(file).map_err(|error| format!("{name}: {error}"))?;
    let mut engine = Engine::new();
    let result = engine.eval_named(&name, &source)?;
    if result != Value::Unspecified {
        println!("{}", engine.write(result)?);
    }
    Ok(ExitCode::SUCCESS)
}

fn source_name(file: Option<&OsStr>) -> Cow<'_, str> {
    file.map_or(Cow::Borrowed("<stdin>"), OsStr::to_string_lossy)
}

fn read_source(file: Option<&OsStr>) -> io::Result<String> {
    match file {
        Some(path) => fs::read_to_string(path),
        None => {
            let mut source = String::new();
            io::stdin().read_to_string(&mut source)?;
            Ok(source)
        }
    }
}
