#![forbid(unsafe_code)]

use std::{env, fs, process::ExitCode};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("scheme-emit-rust: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let Some(file) = args.next() else {
        return Err("usage: scheme-emit-rust FILE ENTRY [HOST ...]".into());
    };
    let Some(entry) = args.next() else {
        return Err("missing entry name".into());
    };
    let hosts: Vec<String> = args.collect();
    let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
    print!(
        "{}",
        scheme::native::emit_rust(&fs::read_to_string(file)?, &entry, &hosts)?
    );
    Ok(())
}
