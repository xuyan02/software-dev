//! The ssh transport's two main paths, over a real `arche serve --stdio`.
//!
//! The unit tests inside `src/transport/ssh.rs` pin the parsing - a URL, an authority,
//! a `PAGELIST` answer read within its bounds - but nothing there runs `ssh_push` or
//! `SshTransport`, and `ssh://` is the transport the deployed remotes use
//! (`deploy/README.md`, and Foundry's `arche_ssh_url`), so a wrong command name or a
//! wrong frame shape would only show up against a real `sshd`. This file closes that
//! gap: a stand-in `ssh` in `PATH` starts the real `arche serve --stdio --root <repo>`
//! and passes the session's pipes straight through, so a clone and a push here run the
//! client's whole command sequence against the server that answers it in production.
//!
//! The stand-in records every argument it was given. That is also the second half of
//! the `--root` contract pinned by `deploy/tests/arche-stdio-args.sh`: the client hands
//! the remote path over as one argument, unchanged (no shell quoting), because
//! `deploy/foundry-arche-stdio` takes everything after `arche serve --stdio --root `
//! from `SSH_ORIGINAL_COMMAND` byte for byte and compares it with the repository the key
//! is for. The assertions below read the recorded arguments back and insist on exactly
//! that shape.
//!
//! Why the `arche` binary and not the crate: `arche-client` cannot spawn the stdio
//! server without depending on `arche-server`, and the workspace's `arche` binary is the
//! process the forced command starts. `cargo test --workspace` builds it next to this
//! test binary (`target/debug/arche`); a tree where only this package was built skips
//! the case with a message saying how to build it, rather than reporting a transport it
//! never ran.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use arche_core::{CommentFilter, Repository};
use tempfile::TempDir;

/// The `arche` binary the stand-in `ssh` runs, from the workspace's build directory.
///
/// This test binary is at `target/debug/deps/ssh_transport-<hash>`, so `arche` is two
/// directories up. `ARCHE_SERVE_BIN` overrides the path for a build that puts it
/// somewhere else.
fn arche_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ARCHE_SERVE_BIN") {
        return Some(PathBuf::from(path));
    }
    let test_binary = std::env::current_exe().ok()?;
    let path = test_binary.parent()?.parent()?.join("arche");
    path.is_file().then_some(path)
}

/// A stand-in for `ssh` in `PATH`, plus the arguments it recorded.
///
/// It does what `deploy/foundry-arche-stdio` does with a session - run
/// `arche serve --stdio --root <path>`, with the path as one word, its stdin and stdout
/// being the session's - and it writes down every argument it was given first, so a test
/// can assert what the client actually sent.
struct FakeSsh {
    /// Held for its lifetime: the directory this stand-in and its argument log live in,
    /// and the one `PATH` names while a test runs.
    _dir: TempDir,
    log: PathBuf,
}

impl FakeSsh {
    /// Install the stand-in into a fresh directory and put it first in `PATH`.
    fn install(arche: &Path) -> Self {
        let dir = TempDir::new().expect("a temporary directory");
        let log = dir.path().join("args");
        let script = dir.path().join("ssh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 # A stand-in for `ssh`: it records the arguments `arche-client` sent, then\n\
                 # runs what the deployed forced command runs - `arche serve --stdio` with the\n\
                 # last argument as `--root`, handed over as one word.\n\
                 set -eu\n\
                 : > {log}\n\
                 for arg in \"$@\"; do\n\
                 \tprintf '%s\\n' \"$arg\" >> {log}\n\
                 done\n\
                 for last in \"$@\"; do :; done\n\
                 exec {arche} serve --stdio --root \"$last\"\n",
                log = shell_quote(&log),
                arche = shell_quote(arche),
            ),
        )
        .expect("write the stand-in ssh");
        let mut permissions = fs::metadata(&script)
            .expect("stat the stand-in")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).expect("make the stand-in executable");

        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![dir.path().to_path_buf()];
        entries.extend(std::env::split_paths(&path));
        let joined = std::env::join_paths(entries).expect("join PATH entries");
        // SAFETY: this test binary contains one test, so no other test thread exists to
        // read the environment while it is replaced, and `PATH` is set before the first
        // `ssh` is spawned (which is what reads it). A test that added a second case to
        // this file would have to set the path once for both, not per test.
        unsafe {
            std::env::set_var("PATH", joined);
        }
        Self { _dir: dir, log }
    }

    /// Every argument of the last `ssh` the client ran, in order.
    fn recorded_args(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .expect("the stand-in ssh recorded its arguments")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The `--root` value the client sent has to be the repository's absolute path as
    /// one argument: unprefixed by quotes, unsplit, and never something a shell parsed.
    /// That is the contract `deploy/foundry-arche-stdio` compares byte for byte.
    fn assert_root_arg(&self, repository: &Path) {
        let args = self.recorded_args();
        let path = repository
            .to_str()
            .expect("the test's repository path is UTF-8");
        assert_eq!(
            args.last().map(String::as_str),
            Some(path),
            "the client did not send {path} as its last argument: {args:?}"
        );
        assert_eq!(
            args.len().checked_sub(2).map(|at| args[at].as_str()),
            Some("--root"),
            "the path was not the value of --root: {args:?}"
        );
        assert!(
            args.iter().all(|arg| !arg.contains('\'')),
            "the client quoted an argument (the wrapper compares bytes, not shell words): \
             {args:?}"
        );
    }
}

/// Quote `value` for the stand-in's `sh`, so a path with a space is still one word.
///
/// The temporary directories this file uses have neither a space nor a quote in them;
/// the assertion keeps that assumption from turning into a silent mis-parse.
fn shell_quote(value: &Path) -> String {
    let text = value.to_str().expect("the test's paths are UTF-8");
    assert!(
        !text.contains('\'') && !text.contains('\n'),
        "{text:?} cannot be quoted by this test"
    );
    format!("'{text}'")
}

/// The remote URL for a repository at an absolute path: `ssh://<host><path>`, which is
/// what a workspace's `remote=` holds.
fn ssh_url(repository: &Path) -> String {
    format!(
        "ssh://arche-test-host{}",
        repository
            .to_str()
            .expect("the test's repository path is UTF-8")
    )
}

/// One clone and one push over the real stdio server.
///
/// Both paths of this transport are exercised: the read side (`REFS`, `PAGELIST`, `GET`,
/// `SOURCE`, `COMMENTS`, `finish`) by the clone, the write side (`BUNDLE`, `COMMENTS`)
/// by the push, and both through the same stand-in `ssh` whose recorded arguments pin
/// the `--root` shape. The clone leaves `refs/remotes/origin/main` at the remote's tip
/// and the records in the workspace; the push moves `refs/heads/work` on the remote and
/// merges the comment store into it.
#[test]
fn a_clone_and_a_push_run_over_ssh_against_a_stdio_server() {
    let Some(arche) = arche_binary() else {
        eprintln!(
            "skipping the ssh transport's end-to-end case: no `arche` binary next to this \
             test binary; build it with `cargo build -p arche` (or name it in \
             ARCHE_SERVE_BIN) and run the case again"
        );
        return;
    };
    let ssh = FakeSsh::install(&arche);

    let remote_dir = TempDir::new().expect("a temporary directory");
    let remote_path = remote_dir.path().join("project");
    let remote = Repository::init(&remote_path).expect("init the remote repository");
    remote.create_technical_system("app").expect("a symbol");
    remote.add_all().expect("stage the symbol");
    let main = remote.commit_index("init", true).expect("commit");
    remote.branch_create("work").expect("a second branch");
    remote.checkout("work", false).expect("check out work");
    remote
        .create_technical_system("second")
        .expect("a symbol on work");
    remote.add_all().expect("stage the symbol");
    remote
        .commit_index("on work", true)
        .expect("commit on work");
    drop(remote);
    let url = ssh_url(&remote_path);

    // The read side: a clone carries the branch it asked for and the records it names,
    // and the remote-tracking ref names the remote's tip.
    let clone_dir = TempDir::new().expect("a temporary directory");
    let cloned = arche_client::clone_from(&url, clone_dir.path().join("clone"), Some("main"))
        .expect("clone over ssh");
    assert_eq!(
        cloned
            .ref_hash("refs/remotes/origin/main")
            .expect("read refs"),
        Some(main),
        "the clone did not point refs/remotes/origin/main at the remote's tip"
    );
    assert!(
        cloned.find_by_qname("technical/app").is_ok(),
        "the clone did not carry the record the listing named"
    );
    ssh.assert_root_arg(&remote_path);

    // The write side: a push publishes the branch it has and the comment store, and the
    // remote answers with the table it merged.
    let push_dir = TempDir::new().expect("a temporary directory");
    let workspace = arche_client::clone_from(&url, push_dir.path().join("clone"), Some("work"))
        .expect("clone the branch to push");
    workspace
        .create_technical_system("third")
        .expect("a symbol to push");
    workspace.add_all().expect("stage the symbol");
    let head = workspace.commit_index("push me", true).expect("commit");
    workspace
        .comment_add("technical/app", "a comment the ssh push carries")
        .expect("add a comment");
    arche_client::push(&workspace, false).expect("push over ssh");
    ssh.assert_root_arg(&remote_path);

    let pushed = Repository::open(&remote_path).expect("open the pushed repository");
    assert_eq!(
        pushed.ref_hash("refs/heads/work").expect("read refs"),
        Some(head),
        "the push did not move refs/heads/work on the remote"
    );
    // The record the commit named is on the remote: a symbol is stored under the hash
    // of its text, and that is the path a transfer asks for.
    let hex = arche_core::SymbolHash::of("third").to_hex();
    let record = format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    assert!(
        pushed
            .record_bytes(&record)
            .expect("read the pushed record")
            .is_some(),
        "the push did not carry the record it committed ({record})"
    );
    let comments = pushed
        .comment_list_on("work", None, CommentFilter::default())
        .expect("read the merged comments");
    assert!(
        comments
            .iter()
            .any(|comment| comment.body == "a comment the ssh push carries"),
        "the push did not merge its comment store into the remote: {comments:?}"
    );
}
