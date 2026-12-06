//! End-to-end transfer: a real `arche_client` clone, push and fetch over HTTP.

mod common;

use common::*;

use std::net::TcpListener;
use std::thread;

use arche_core::{CommentFilter, Repository, SymbolHash};
use arche_server::{ServerOptions, serve_with_listener};
use tempfile::TempDir;

/// The whole transfer chain over HTTP, end to end: a real `arche_client` clones a repository
/// the server serves, pushes a commit and a comment to it, and a second workspace clones
/// what landed - then resolves the comment and pushes that, and a third clone reads the
/// resolution back. It is the only test that runs clone, push and fetch over the transport
/// `arche serve` actually speaks, so a protocol change that breaks them together fails here
/// rather than in a hand-written request no client makes; the single-route tests below pin
/// one rule each.
#[test]
fn clones_pushes_and_fetches_over_http() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo =
        Repository::init_with_source(&server_repo, Some("git@example.test:app.git")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let options = ServerOptions::new(root.path()).protected(Vec::new());
    thread::spawn(move || {
        let _ = serve_with_listener(&options, listener);
    });
    let url = format!("http://{address}/project");

    let first = TempDir::new().unwrap();
    let clone = arche_client::clone_from(&url, first.path(), Some("main")).unwrap();
    assert_eq!(clone.source_url(), Some("git@example.test:app.git"));
    assert!(clone.find_by_qname("technical/app").is_ok());
    clone.create_technical_system("second").unwrap();
    clone.add_all().unwrap();
    clone.commit_index("add second", true).unwrap();
    let comment = clone.comment_add("technical/app", "补充错误码").unwrap();
    arche_client::push(&clone, false).unwrap();

    let pushed = Repository::open(&server_repo).unwrap();
    let server_head = pushed.ref_hash("refs/heads/main").unwrap().unwrap();
    assert_eq!(server_head, clone.head_commit().unwrap());
    assert_eq!(
        pushed
            .comment_list_on("main", None, CommentFilter::default())
            .unwrap()[0]
            .body,
        "补充错误码"
    );

    let second = TempDir::new().unwrap();
    let fetched = arche_client::clone_from(&url, second.path(), Some("main")).unwrap();
    assert_eq!(fetched.source_url(), Some("git@example.test:app.git"));
    assert!(fetched.find_by_qname("technical/second").is_ok());
    fetched
        .comment_resolve(comment.id, "已补充", "reviewer-agent")
        .unwrap();
    arche_client::push(&fetched, false).unwrap();

    let refreshed = TempDir::new().unwrap();
    let fetched_again = arche_client::clone_from(&url, refreshed.path(), Some("main")).unwrap();
    let comments = fetched_again
        .comment_list(None, CommentFilter::default())
        .unwrap();
    assert_eq!(comments.len(), 1);
    assert!(comments[0].resolved);
    assert_eq!(comments[0].conclusion, "已补充");
}

/// A push publishes a branch and says so here: `refs/remotes/origin/<branch>` is what
/// the next push sends as the branch's `expected`, and the remote compares it strictly.
/// One Foundry workspace pushes once per stage with no fetch in between, so a workspace
/// that kept the pre-push value was answered with a 409 against its own previous push -
/// and a retry after a push that landed its branch but failed on the comments could
/// never succeed.
#[test]
fn a_second_push_from_the_same_workspace_is_not_refused() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo = Repository::init(&server_repo).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);

    let address = serve(&root);
    let url = format!("http://{address}/project");
    let workspace = TempDir::new().unwrap();
    let clone = arche_client::clone_from(&url, workspace.path(), Some("main")).unwrap();

    clone.comment_add("technical/app", "补充错误码").unwrap();
    clone.create_technical_system("second").unwrap();
    clone.add_all().unwrap();
    clone.commit_index("add second", true).unwrap();
    arche_client::push(&clone, false).unwrap();

    // The same tip, only the comment store changed: this push publishes no ref, so it
    // must not be judged against a branch value the first push made stale.
    clone.comment_add("technical/app", "再补一条").unwrap();
    arche_client::push(&clone, false).unwrap();

    // And a push that does carry a new commit, still without a fetch in between.
    clone.create_technical_system("third").unwrap();
    clone.add_all().unwrap();
    let head = clone.commit_index("add third", true).unwrap();
    arche_client::push(&clone, false).unwrap();

    assert_eq!(
        clone.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the push did not record the tip it left on the remote"
    );

    let pushed = Repository::open(&server_repo).unwrap();
    assert_eq!(pushed.ref_hash("refs/heads/main").unwrap(), Some(head));
    let bodies: Vec<String> = pushed
        .comment_list_on("main", None, CommentFilter::default())
        .unwrap()
        .into_iter()
        .map(|comment| comment.body)
        .collect();
    assert_eq!(bodies, ["补充错误码", "再补一条"]);
}

/// A pack is named after the record set it holds, so the server's pack gets a new
/// name whenever a push adds records to it. A client that cloned before must not
/// decide, from a file it holds under the old name, that the records of the new tip
/// are already here: a fetch after a push has to bring the new commit and move
/// `refs/remotes/origin/main`. Otherwise `arche pull --discard` resets the branch to
/// the **old** remote tip and reports success.
#[test]
fn a_fetch_after_a_push_brings_the_new_tip() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let address = serve(&root);
    let url = format!("http://{address}/project");

    let first = TempDir::new().unwrap();
    let fetcher = arche_client::clone_from(&url, first.path(), Some("main")).unwrap();
    let before = fetcher.head_commit().unwrap();

    // Another client pushes a commit to the same server.
    let second = TempDir::new().unwrap();
    let pusher = arche_client::clone_from(&url, second.path(), Some("main")).unwrap();
    pusher.create_technical_system("pushed").unwrap();
    pusher.add_all().unwrap();
    let pushed = pusher.commit_index("a new tip", false).unwrap();
    arche_client::push(&pusher, false).unwrap();

    // The first client fetches the branch, as every `pull` does.
    arche_client::fetch(&fetcher).unwrap();

    assert_eq!(
        fetcher.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(pushed),
        "the fetch left the remote-tracking ref at the old tip"
    );
    assert_eq!(
        fetcher.head_commit().unwrap(),
        before,
        "a fetch moved the local branch"
    );
    assert!(
        fetcher
            .has_record(arche_core::pack::PackKind::Commit, pushed.0)
            .unwrap(),
        "the records of the new tip never arrived"
    );
}

/// A fetch carries what the two ends differ by, not what the repository holds. A
/// client that cloned before a push has every record but the new ones; a listing of
/// records is what lets it ask that per record. The pack the server holds is the
/// whole repository, so a fetch that cannot answer that question carries the pack
/// again - the cost of a transfer would then follow the size of the repository
/// rather than the size of the change.
#[test]
fn a_fetch_after_a_push_carries_only_the_new_records() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo = Repository::init(&server_repo).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);
    let server = serve(&root);
    let (proxied, seen) = counting_proxy(server);

    let first = TempDir::new().unwrap();
    let fetcher = arche_client::clone_from(
        &format!("http://{proxied}/project"),
        first.path(),
        Some("main"),
    )
    .unwrap();
    let already = fetcher.all_record_listing().unwrap();
    assert!(!already.is_empty());

    let second = TempDir::new().unwrap();
    let pusher = arche_client::clone_from(
        &format!("http://{server}/project"),
        second.path(),
        Some("main"),
    )
    .unwrap();
    pusher.create_technical_system("pushed").unwrap();
    pusher.add_all().unwrap();
    let pushed = pusher.commit_index("a new tip", false).unwrap();
    arche_client::push(&pusher, false).unwrap();
    // From here on, what the proxy records is what the fetch asks for.
    seen.lock().unwrap().clear();

    arche_client::fetch(&fetcher).unwrap();

    assert_eq!(
        fetcher.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(pushed),
        "the fetch left the remote-tracking ref at the old tip"
    );
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|path| path.strip_prefix("/project/files/").map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        !asked.iter().any(|relative| relative.starts_with("packs/")),
        "the fetch carried the pack, which is the whole repository: {asked:?}"
    );
    for relative in &asked {
        assert!(
            !already.contains(relative),
            "{relative} is already here and was carried again"
        );
    }
    assert!(
        !asked.is_empty(),
        "the fetch carried nothing at all; the new tip's records have to come"
    );
}

/// `pull` asks a server for the files of one branch, and a server repacks after
/// every push: the symbol records are inside a pack by then. A branch listing
/// built from the `symbols/` directory alone therefore lands the new objects on
/// the fetching side without the symbols they name, and `pull` reports success
/// while the branch cannot be read.
#[test]
fn a_branch_listing_names_the_symbols_that_moved_into_a_pack() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo = Repository::init(&server_repo).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);

    let address = serve(&root);
    let url = format!("http://{address}/project");
    let first = TempDir::new().unwrap();
    let clone = arche_client::clone_from(&url, first.path(), Some("main")).unwrap();

    // The server moves the branch on and repacks, the way it does after a push.
    let repo = Repository::open(&server_repo).unwrap();
    repo.create_technical_system("second").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("second", true).unwrap();
    repo.repack().unwrap();
    assert!(
        arche_core::util::list_files(&repo.dir().join("symbols"))
            .unwrap()
            .is_empty(),
        "the symbols are still loose; the test would not cover the pack"
    );
    drop(repo);

    arche_client::pull(&clone, false, false).unwrap();
    assert!(clone.find_by_qname("technical/second").is_ok());
    assert!(
        clone.resolve(SymbolHash::of("technical/second")).is_ok(),
        "the pull landed the objects of the new system without its symbols"
    );
}

/// A clone that is not told a branch is built around the remote's `main`, and not around the
/// first name the remote's ref listing gives: `code/<task-id>` sorts before `main`, and a
/// repository shaped that way - `main` plus one branch per task - is exactly what a Foundry
/// project repository is. A clone that landed on a task's branch would report it in `arche
/// status`, and the `arche push` that follows pushes the branch a workspace is on, so a
/// commit meant for `main` would move that task's branch instead.
#[test]
fn a_clone_without_a_branch_is_built_around_the_remotes_main() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo = Repository::init(&server_repo).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    let main = repo.ref_hash("refs/heads/main").unwrap().unwrap();
    // A branch of one task, whose name is the one a ref listing sorts first.
    repo.set_ref("refs/heads/code/task", main).unwrap();
    drop(repo);
    let address = serve(&root);
    let url = format!("http://{address}/project");

    let cloned = TempDir::new().unwrap();
    let clone = arche_client::clone_from(&url, cloned.path(), None).unwrap();
    assert_eq!(
        clone.current_branch().unwrap(),
        "main",
        "the clone was built around a branch the remote sorts first, not around its main"
    );
    assert_eq!(clone.head_commit().unwrap(), main);
    assert!(
        clone
            .remote_branches()
            .unwrap()
            .iter()
            .any(|(name, _)| name == "code/task"),
        "the clone does not name the remote's other branch"
    );
}

/// The client half of the rule above: the sentence this server writes for a name that names
/// no repository is what a `clone` against a misspelt remote shows, and it is read from the
/// first ref listing of a transfer - the one asked before any lock of the workspace is held -
/// so the wait that reading a failed answer's body costs is not one another `fetch`, `pull`
/// or `push` of the same workspace queues on.
#[test]
fn a_clone_against_a_name_that_names_no_repository_reads_what_the_server_said() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    let target = TempDir::new().unwrap();
    let error = arche_client::clone_from(
        &format!("http://{address}/typo"),
        target.path(),
        Some("main"),
    )
    .expect_err("a name that names no repository was cloned");
    let message = format!("{error:#}");
    assert!(
        message.contains("is not an Arche repository"),
        "the clone did not report what the server said: {message}"
    );
    assert!(
        message.contains("404"),
        "the status of the answer was lost: {message}"
    );
}

/// A client's record listing names every record the repository can serve, not the
/// pack that stores them. A pack's name is the hash of the whole record set it
/// holds, which says nothing about one of its records, and this server repacks after
/// every push - so a listing of the files on disk is a listing of one pack. What a
/// transfer has to answer is "do I have these records", one record at a time.
#[test]
fn a_full_listing_names_records_rather_than_the_pack_that_holds_them() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    let repo = Repository::init(&server_repo).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    // What a push does to the server: the loose records move into the one pack.
    repo.repack().unwrap();
    assert!(
        arche_core::util::list_files(&repo.dir().join("commits"))
            .unwrap()
            .is_empty(),
        "the commits are still loose; the test would not cover the pack"
    );
    drop(repo);
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/project/files", b"");
    assert_eq!(status, 200);
    let listing = String::from_utf8(body).unwrap();
    assert!(
        !listing
            .lines()
            .any(|relative| relative.starts_with("packs/")),
        "the listing names the pack rather than the records inside it: {listing}"
    );
    for prefix in ["commits/", "objects/", "symbols/"] {
        assert!(
            listing.lines().any(|relative| relative.starts_with(prefix)),
            "the listing names no {prefix} record: {listing}"
        );
    }
    // Every listed name is a record the fetch can ask for: a listing that cannot be
    // served is a transfer that stops at the first name.
    for relative in listing.lines() {
        let (status, _) =
            request_with_body(address, "GET", &format!("/project/files/{relative}"), b"");
        assert_eq!(status, 200, "{relative} was listed but cannot be served");
    }
}
