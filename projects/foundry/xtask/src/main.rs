//! Workspace tasks. Run with `cargo xtask <command>`.
//!
//! The alias lives in the repository's `.cargo/config.toml`
//! (`xtask = "run -p xtask --"`); without it cargo looks for a `cargo-xtask`
//! binary on PATH and stops with `error: no such command: xtask`. `cargo
//! run -p xtask -- <command>` always works as well.

use std::process::Command;

fn main() {
    let task = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "check".to_string());
    match task.as_str() {
        "fmt" => run(&["fmt", "--all"]),
        "lint" => run(&[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ]),
        "test" => run(&["test", "--workspace"]),
        // The gate is one command, and it is the repository's script: `check` used to run
        // only fmt/clippy/test, so a task-runner check answered green while `deny.toml`'s
        // licence/advisory/dependency rule, the standalone workspaces' gates and the editor
        // build were never looked at - the README called both "the same gate".
        "check" => run_script("scripts/check-all.sh"),
        other => {
            eprintln!("unknown task {other:?}; expected fmt, lint, test or check");
            std::process::exit(2);
        }
    }
}

/// Run one repository script with the repository root as its working directory.
fn run_script(relative: &str) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("xtask lives at projects/<project>/xtask")
        .to_path_buf();
    let path = root.join(relative);
    println!("> {}", path.display());
    let status = Command::new("bash")
        .arg(&path)
        .current_dir(&root)
        .status()
        .unwrap_or_else(|error| {
            eprintln!("failed to run {}: {error}", path.display());
            std::process::exit(1);
        });
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn run(args: &[&str]) {
    println!("> cargo {}", args.join(" "));
    let status = Command::new("cargo")
        .args(args)
        .status()
        .unwrap_or_else(|error| {
            eprintln!("failed to run cargo: {error}");
            std::process::exit(1);
        });
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}
