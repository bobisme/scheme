use std::{env, ffi::OsString, fmt::Write as _, process::ExitCode};

use scheme::{SourceLocation, check_syntax};

use super::{read_source, source_name};

const HELP: &str = "Check Scheme reader syntax without evaluating the script.

Usage: scheme check [--format <text|json>] [FILE | -]

Examples:
  scheme check script.scm
  scheme check --format json - < script.scm

For automated use, check the source, repair any reported syntax error, then
run the script and its behavior checks. JSON success goes to stdout.
JSON diagnostics go to stderr.

Exit status: 0 valid reader syntax, 1 syntax or usage error, 2 input error.";

#[derive(Clone, Copy)]
enum Format {
    Text,
    Json,
}

impl Format {
    fn parse(format: &str) -> Result<Self, String> {
        match format {
            "text" | "pretty" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            _ => Err(format!(
                "unknown check format {format:?}. Use text or json."
            )),
        }
    }
}

pub(super) fn run(
    mut args: impl Iterator<Item = OsString>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut format = None;
    let mut file = None;
    let mut options = true;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if options && text != "-" && text.starts_with('-') {
            match text.as_ref() {
                "--help" | "-h" => {
                    println!("{HELP}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--" => options = false,
                "--json" => format = Some(Format::Json),
                "--format" => {
                    let value = args
                        .next()
                        .ok_or("missing check format. Use text or json.")?;
                    format = Some(Format::parse(&value.to_string_lossy())?);
                }
                inline if inline.starts_with("--format=") => {
                    format = Some(Format::parse(&inline["--format=".len()..])?);
                }
                _ => {
                    return Err(format!(
                        "unknown check option {text:?}. See 'scheme check --help'."
                    )
                    .into());
                }
            }
        } else if file.replace(arg).is_some() {
            return Err("check expects at most one input file".into());
        }
    }
    let format = match format {
        Some(format) => format,
        None => match env::var("FORMAT") {
            Ok(format) => Format::parse(&format)?,
            Err(_) => Format::Text,
        },
    };
    let file = file.as_deref().filter(|name| *name != "-");
    let name = source_name(file);
    let source = match read_source(file) {
        Ok(source) => source,
        Err(error) => {
            Finding {
                name: &name,
                code: "input-error",
                message: &error.to_string(),
                source: "",
                location: None,
                end_of_input: None,
                expected_closer: None,
            }
            .print(format);
            return Ok(ExitCode::from(2));
        }
    };
    match check_syntax(&source) {
        Ok(()) => {
            match format {
                Format::Text => println!("OK"),
                Format::Json => println!(r#"{{"valid":true,"diagnostics":[],"advice":[]}}"#),
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => {
            let code = error.code();
            Finding {
                name: &name,
                code: code.as_str(),
                message: error.message(),
                source: &source,
                location: error.location(),
                end_of_input: error.end_of_input(),
                expected_closer: code.expected_closer(),
            }
            .print(format);
            Ok(ExitCode::FAILURE)
        }
    }
}

struct Finding<'a> {
    name: &'a str,
    code: &'static str,
    message: &'a str,
    source: &'a str,
    location: Option<SourceLocation>,
    end_of_input: Option<SourceLocation>,
    expected_closer: Option<&'static str>,
}

impl Finding<'_> {
    fn print(&self, format: Format) {
        match format {
            Format::Text => self.print_text(),
            Format::Json => eprintln!("{}", self.json()),
        }
    }

    fn print_text(&self) {
        if let Some(location) = self.location {
            eprintln!(
                "{}:{}:{}: {} [{}]",
                self.name, location.line, location.column, self.message, self.code,
            );
            eprintln!("  | {}", excerpt(self.source, location.byte_offset));
        } else {
            eprintln!("{}: {} [{}]", self.name, self.message, self.code);
        }
        if let (Some(end), Some(closer)) = (self.end_of_input, self.expected_closer) {
            eprintln!(
                "  Reached end of input at {}:{} while looking for {closer:?}.",
                end.line, end.column,
            );
            eprintln!("  | {}", excerpt(self.source, self.source.trim_end().len()));
        }
    }

    fn json(&self) -> String {
        let mut output = String::from(r#"{"valid":false,"diagnostics":[{"source":"#);
        json_string(&mut output, self.name);
        output.push_str(r#","code":"#);
        json_string(&mut output, self.code);
        output.push_str(r#","message":"#);
        json_string(&mut output, self.message);
        if let Some(location) = self.location {
            output.push_str(r#","location":"#);
            json_location(&mut output, location);
            output.push_str(r#","excerpt":"#);
            json_string(&mut output, &excerpt(self.source, location.byte_offset));
        }
        if let (Some(end), Some(closer)) = (self.end_of_input, self.expected_closer) {
            output.push_str(r#","expected_closer":"#);
            json_string(&mut output, closer);
            output.push_str(r#","end_of_input":"#);
            json_location(&mut output, end);
            output.push_str(r#","last_line_excerpt":"#);
            json_string(
                &mut output,
                &excerpt(self.source, self.source.trim_end().len()),
            );
        }
        output.push_str(r#"}],"advice":[]}"#);
        output
    }
}

fn json_location(output: &mut String, location: SourceLocation) {
    write!(
        output,
        r#"{{"byte_offset":{},"line":{},"column":{}}}"#,
        location.byte_offset, location.line, location.column,
    )
    .unwrap();
}

fn json_string(output: &mut String, value: &str) {
    output.push('"');
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\0'..='\x1f' => write!(output, "\\u{:04x}", ch as u32).unwrap(),
            _ => output.push(ch),
        }
    }
    output.push('"');
}

fn excerpt(source: &str, offset: usize) -> String {
    let before = source[..offset].rsplit(['\r', '\n']).next().unwrap_or("");
    let after = source[offset..].split(['\r', '\n']).next().unwrap_or("");
    let start = before.char_indices().rev().nth(59).map_or(0, |(i, _)| i);
    let end = after.char_indices().nth(60).map_or(after.len(), |(i, _)| i);
    let mut excerpt = String::new();
    if start != 0 {
        excerpt.push('…');
    }
    for ch in before[start..].chars().chain(after[..end].chars()) {
        match ch {
            '\t' => excerpt.push('\t'),
            ch if ch.is_control() => excerpt.extend(ch.escape_default()),
            ch => excerpt.push(ch),
        }
    }
    if end < after.len() {
        excerpt.push('…');
    }
    excerpt
}
