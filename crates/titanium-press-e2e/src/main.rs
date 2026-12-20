//! The titanium-press peer of the Docker end-to-end tests (`tests/e2e/`).
//!
//! The harness runs this binary in a container, with the data on standard
//! input and the result on standard output, against the reference tools of
//! each format:
//!
//! - `capabilities`: what the peer can do, one `compress:<format>` or
//!   `decompress:<format>` line per operation, with the format names of
//!   [`Format::name`]. The harness runs the titanium-press scenarios of these
//!   operations and keeps the others pending (`tests/e2e/README.md`);
//! - `version`: the peer's version;
//! - `compress <format>`: compresses standard input to standard output;
//! - `decompress <format>`: decompresses standard input to standard output.
//!
//! titanium-press implements no encoder or decoder yet, so the peer reports no
//! capabilities and refuses every operation.

use std::process::ExitCode;

use titanium_press::Format;

/// What the peer can do, in the harness's names.
const CAPABILITIES: &[&str] = &[];

const USAGE: &str = "usage: titanium-press-e2e <capabilities | version | \
                     compress <format> | decompress <format>>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["capabilities"] => {
            for capability in CAPABILITIES {
                println!("{capability}");
            }
            ExitCode::SUCCESS
        }
        ["version"] => {
            println!("titanium-press-e2e {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [operation @ ("compress" | "decompress"), format] => {
            let Ok(format) = format.parse::<Format>() else {
                eprintln!("unknown format `{format}`\n{USAGE}");
                return ExitCode::from(2);
            };
            let capability = format!("{operation}:{format}");
            if !CAPABILITIES.contains(&capability.as_str()) {
                eprintln!("titanium-press does not implement `{capability}` yet");
                return ExitCode::from(3);
            }
            // Every capability above needs its operation here.
            eprintln!("`{capability}` has no implementation in titanium-press-e2e");
            ExitCode::FAILURE
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
