//! Minimal local entry point for future commands.
//! The binary name is a deliberate placeholder: the product and CLI name are undecided.

const USAGE: &str = "\
placeholder-cli (placeholder name; product and CLI name undecided)

Usage: placeholder-cli [OPTIONS]

Options:
  -h, --help     Print usage and exit
  -V, --version  Print version and exit
";

fn run(args: &[String]) -> Result<String, String> {
    let mut help = false;
    let mut version = false;

    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => help = true,
            "-V" | "--version" => version = true,
            other => return Err(format!("error: unexpected argument '{other}'\n\n{USAGE}")),
        }
    }

    if help {
        return Ok(USAGE.to_owned());
    }
    if version {
        return Ok(format!("placeholder-cli {}\n", env!("CARGO_PKG_VERSION")));
    }
    Ok(USAGE.to_owned())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => print!("{output}"),
        Err(message) => {
            eprint!("{message}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn help_prints_usage() {
        let output = run(&args(&["--help"])).expect("--help should succeed");
        assert!(output.contains("Usage: placeholder-cli"));
    }

    #[test]
    fn short_help_prints_usage() {
        let output = run(&args(&["-h"])).expect("-h should succeed");
        assert_eq!(output, USAGE);
    }

    #[test]
    fn no_args_prints_usage() {
        assert_eq!(run(&[]).expect("no args should succeed"), USAGE);
    }

    #[test]
    fn version_prints_version() {
        let output = run(&args(&["--version"])).expect("--version should succeed");
        assert!(output.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn unknown_argument_is_an_error() {
        let error = run(&args(&["--unknown"])).expect_err("unknown arg should fail");
        assert!(error.contains("unexpected argument"));
        assert!(error.contains("Usage:"));
    }
}
