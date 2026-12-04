//! README quick-start commands must name real CLI subcommands.

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn readme_priora_subcommands(readme: &str) -> BTreeSet<String> {
    let mut commands = BTreeSet::new();
    for line in readme.lines() {
        let trimmed = line.trim();
        let rest = trimmed.strip_prefix("priora ").or_else(|| {
            trimmed
                .strip_prefix('`')
                .and_then(|inner| inner.strip_suffix('`'))
                .and_then(|inner| inner.strip_prefix("priora "))
        });
        let Some(rest) = rest else {
            continue;
        };
        let token = rest.split_whitespace().next().unwrap_or("");
        if token.is_empty() || token.starts_with('-') {
            continue;
        }
        commands.insert(token.to_owned());
    }
    commands
}

#[test]
fn readme_quick_start_subcommands_exist_in_the_cli() {
    let readme = fs::read_to_string(format!("{MANIFEST}/README.md")).expect("README.md");
    let mentioned = readme_priora_subcommands(&readme);
    assert!(
        mentioned.contains("collect-search")
            && mentioned.contains("schema")
            && mentioned.contains("query")
            && mentioned.contains("preflight"),
        "README quick start should mention collect-search, schema, query, and preflight; found {mentioned:?}"
    );
    let known: BTreeSet<_> = priora::cli::SUBCOMMANDS.iter().copied().collect();
    for command in &mentioned {
        assert!(
            known.contains(command.as_str()),
            "README names unknown subcommand '{command}'; known: {known:?}"
        );
    }
}

#[test]
fn subcommands_constant_lists_every_command_documented_in_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .arg("--help")
        .output()
        .expect("priora --help");
    let usage = String::from_utf8_lossy(&output.stdout);
    for command in priora::cli::SUBCOMMANDS {
        assert!(
            usage.contains(&format!("priora {command}")),
            "SUBCOMMANDS entry '{command}' missing from CLI usage text"
        );
    }
}
