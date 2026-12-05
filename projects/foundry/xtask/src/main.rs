//! Workspace tasks. Run with `cargo xtask <command>`.
//!
//! The alias lives in the repository's `.cargo/config.toml`
//! (`xtask = "run --locked -p xtask --"`); without it cargo looks for a
//! `cargo-xtask` binary on PATH and stops with `error: no such command: xtask`.
//!
//! The `--locked` in the alias covers the step before this binary starts: cargo
//! resolves dependencies for xtask itself, so an alias without it could rewrite
//! `Cargo.lock` and leave the tasks below reading a lock the run had just
//! written. Spelling the task runner out therefore has to carry the same flag:
//! `cargo run --locked -p xtask -- <command>`. `cargo run -p xtask -- <command>`
//! still works, but it may update the lock before the task runs, so it is not
//! the gate.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let task = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "check".to_string());
    match task.as_str() {
        "fmt" => run(&["fmt", "--all"]),
        // `lint` and `test` take `--locked` for the same reason the gate does: they resolve
        // dependencies, so without it cargo rewrites `Cargo.lock` and answers green while the
        // manifest and the lock disagree - the state `scripts/check-all.sh` then rejects.
        // `fmt` does not resolve dependencies, so it has no such flag.
        "lint" => run(&[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ]),
        "test" => run(&["test", "--workspace", "--locked"]),
        // The gate is one command, and it is the repository's script: `check` used to run
        // only fmt/clippy/test, so a task-runner check answered green while `deny.toml`'s
        // license/advisory policy, the dependency-direction rule in `deny-layers.toml`, the
        // standalone workspaces' gates and the editor build were never looked at - the README
        // called both "the same gate".
        "check" => run_script("scripts/check-all.sh"),
        other => {
            eprintln!("unknown task {other:?}; expected fmt, lint, test or check");
            std::process::exit(2);
        }
    }
}

/// The workspace every task runs in.
///
/// `cargo` resolves the workspace from its working directory, so running `fmt`/`lint`/`test`
/// wherever the caller happens to stand made `cargo xtask test` run only a nested workspace
/// (for example a capsule that declares its own `[workspace]`) while `cargo xtask check`
/// covered the whole repository. Both now start from this one root.
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("xtask lives at projects/<project>/xtask")
        .to_path_buf()
}

/// Run one repository script with the repository root as its working directory.
fn run_script(relative: &str) {
    let root = repository_root();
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
    let root = repository_root();
    println!("> cargo {} (in {})", args.join(" "), root.display());
    let status = Command::new("cargo")
        .args(args)
        .current_dir(&root)
        .status()
        .unwrap_or_else(|error| {
            eprintln!("failed to run cargo: {error}");
            std::process::exit(1);
        });
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}
