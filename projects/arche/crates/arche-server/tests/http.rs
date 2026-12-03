use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arche_core::pack::{PushBundle, encode_bundle};
use arche_core::protocol::record_files;
use arche_core::{CommentFilter, Repository, SymbolHash};
use arche_server::{ServerOptions, serve_with_listener};
use tempfile::TempDir;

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

/// Start a server over `root` and return its address.
fn serve(root: &TempDir) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let options = ServerOptions::new(root.path()).protected(Vec::new());
    thread::spawn(move || {
        let _ = serve_with_listener(&options, listener);
    });
    address
}

/// One request, one connection: the status code the server answered with.
fn request(address: SocketAddr, method: &str, path: &str, body: &[u8]) -> u16 {
    request_with(address, method, path, body, None)
}

/// The same request, with a bearer token when the client presents one.
fn request_with(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
    authorization: Option<&str>,
) -> u16 {
    let mut stream = TcpStream::connect(address).unwrap();
    let authorization = match authorization {
        Some(value) => format!("Authorization: {value}\r\n"),
        None => String::new(),
    };
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n{authorization}\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    line.split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0)
}

/// A request whose body this server cannot frame is the request's own answer, not an empty
/// body: a chunked `PUT refs` used to be read as "no body", routed on empty refs and answered
/// `200` - a push reported as landed whose refs were never read.
#[test]
fn a_body_that_is_not_framed_by_content_length_is_refused() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    // Chunked, which this server does not implement.
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "PUT /project/refs HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n\
         0\r\n\r\n"
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(
        line.contains("400"),
        "a chunked body was not refused: {line:?}"
    );

    // A body with no `Content-Length` at all: the same, rather than an empty one.
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "PUT /project/refs HTTP/1.1\r\nHost: test\r\n\r\nrefs/heads/main 0\r\n"
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(
        line.contains("400"),
        "an unframed body was not refused: {line:?}"
    );
}

/// An empty body is still a body: what the server reads is `Content-Length: 0`, which the
/// routes judge on their own (an empty `PUT refs` moves no refs and is answered `200`).
#[test]
fn an_empty_body_is_read_as_one() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);
    assert_eq!(request(address, "PUT", "/project/refs", b""), 200);
}

/// Open a push session the way a client does: the server names the session, and every later
/// request of that upload carries the name it answered. A client cannot bring the name
/// itself, because two uploads that picked the same one would stage into one area and
/// publish each other's records, so the id comes back here and is used from then on.
fn push_session(address: SocketAddr) -> String {
    let (status, body) = request_with_body(address, "POST", "/project/push-session", b"");
    assert_eq!(status, 200, "the server did not open a push session");
    String::from_utf8(body).expect("a session name is text")
}

/// An upper bound on the sessions one server stages at once: the step of the test below that
/// opens sessions until one is refused only needs a number no server passes, so the table's
/// own `MAX_PUSH_SESSIONS` stays the number that is enforced.
const MAX_SESSIONS_THE_TABLE_MAY_HOLD: usize = 4096;

/// The session table is the server's capacity, not the request's mistake: an upload that
/// arrives while `MAX_PUSH_SESSIONS` are already staged is answered `503 Service
/// Unavailable` - "busy, try again" - rather than `400`, which says "your request is wrong"
/// to a client that then never retries, or `500`, which says this server is broken. The
/// rows are given back when an upload is published or goes idle, so the same request
/// succeeds later.
///
/// The table holds the uploads that are staged *across* requests, so a bundle push - which
/// stages, publishes and gives its area up within one request - is not one of them and is
/// not refused while the table is full: what bounds it is its own request, and its session
/// never takes a row (`PushSession::open`, not `PushSessions::open`).
#[test]
fn a_full_session_table_is_answered_as_busy() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);
    // Open sessions until the table refuses one: what is being read is the answer to that
    // refusal, not the number the table happens to hold.
    let mut refusal = None;
    for _ in 0..(MAX_SESSIONS_THE_TABLE_MAY_HOLD + 1) {
        let (status, body) = request_with_body(address, "POST", "/project/push-session", b"");
        if status != 200 {
            refusal = Some((status, String::from_utf8_lossy(&body).into_owned()));
            break;
        }
    }
    let (status, body) = refusal.expect("the server opened push sessions without a bound");
    assert_eq!(
        status, 503,
        "a full session table was answered {status}: {body}"
    );
    assert!(
        body.contains("too many push sessions"),
        "the answer does not say what the server is full of: {body}"
    );
    // A bundle push holds its own area for the length of its request only, so the full table
    // is not a state it can be refused with: the same "busy" answer here would tell a client
    // to wait for rows it does not need.
    let bundle = encode_bundle(&PushBundle {
        records: Vec::new(),
        refs: Vec::new(),
    });
    let (status, body) = request_with_body(address, "POST", "/project/push", &bundle);
    assert_eq!(
        status,
        200,
        "a push that needed no row of the full table was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
}

/// A session the server cannot open is the server's own failure: nothing in the request is
/// the client's (the session and its area are the server's), so a staging area or a lease
/// that cannot be written is answered `500` - on both routes that open one - and not `400`.
#[test]
fn a_session_the_server_cannot_open_is_a_server_error() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    // The staging areas and their leases live in `incoming/`, one entry per session: a file
    // there can hold neither, so naming a session fails the way a full or unwritable disk
    // would.
    let incoming = repo.dir().join("incoming");
    let _ = fs::remove_dir_all(&incoming);
    fs::write(&incoming, b"not a directory").unwrap();
    let address = serve(&root);
    let (status, body) = request_with_body(address, "POST", "/project/push-session", b"");
    assert_eq!(
        status,
        500,
        "a session the server could not open was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
    let bundle = encode_bundle(&PushBundle {
        records: Vec::new(),
        refs: Vec::new(),
    });
    let (status, body) = request_with_body(address, "POST", "/project/push", &bundle);
    assert_eq!(
        status,
        500,
        "a push whose session could not be opened was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
}

/// A ref update that moves a protected branch is refused unless the request carries the
/// admin token - and the refusal is the same rule a stdio session is judged by, because
/// both transports reach it through the shared push commit.
#[test]
fn refuses_a_protected_branch_without_the_admin_token() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    // A commit on another branch, so the ref update moves `main` onto a commit this
    // repository can serve: what decides it is then the branch rule and nothing else.
    repo.branch_create("feature").unwrap();
    repo.checkout("feature", false).unwrap();
    repo.create_technical_system("second").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("second", true).unwrap();
    let tip = repo.ref_hash("refs/heads/feature").unwrap().unwrap();
    // The value the client last saw `main` at: the expectation a push carries.
    let base = repo.ref_hash("refs/heads/main").unwrap().unwrap();
    drop(repo);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let options = ServerOptions::new(root.path()).admin_token(Some("admin-secret".to_owned()));
    thread::spawn(move || {
        let _ = serve_with_listener(&options, listener);
    });

    let body = format!("main\t{}\t{}\t1\n", base.to_hex(), tip.to_hex());
    assert_eq!(
        request_with(address, "PUT", "/project/refs", body.as_bytes(), None),
        403,
        "a protected branch was moved without the admin token"
    );
    assert_eq!(
        request_with(
            address,
            "PUT",
            "/project/refs",
            body.as_bytes(),
            Some("Bearer admin-secret")
        ),
        200,
        "the admin token did not move a protected branch"
    );

    let repo = Repository::open(root.path().join("project")).unwrap();
    assert_eq!(repo.ref_hash("refs/heads/main").unwrap(), Some(tip));
}

/// A record written on its own becomes reachable only through a later, separate
/// refs request. No lock can cover the window between the two, so a collection
/// pass would delete the record inside it; the server therefore refuses to take
/// records outside a push session - and says which request would open one, in
/// this transport's own syntax.
#[test]
fn refuses_a_record_written_outside_a_push_session() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    let relative = format!("objects/ab/cd/{}", "ab".repeat(32));
    let (status, body) = request_with_body(
        address,
        "PUT",
        &format!("/project/files/{relative}"),
        b"record",
    );

    assert_eq!(status, 400, "the server took a record outside a session");
    let body = String::from_utf8(body).unwrap();
    assert!(
        body.contains("record writes require a push session"),
        "the refusal does not state the rule: {body:?}"
    );
    assert!(
        body.contains("?push="),
        "the refusal does not name the request that opens a session here: {body:?}"
    );
    assert!(
        !repo.dir().join(&relative).exists(),
        "the refused record landed in the record tree"
    );
}

/// A session belongs to one upload, and the server names it: a request that brings a name of
/// its own has no area here. Two clients that picked one name would otherwise be one session -
/// one staging area holding both their records, and the first `PUT refs` publishing what the
/// other was still writing while its remaining records went to an area that request had
/// already given up.
#[test]
fn a_push_session_is_named_by_the_server_and_not_by_the_request() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let address = serve(&root);

    let text = "a symbol";
    let hash = SymbolHash::of(text).to_hex();
    let relative = format!("symbols/{}/{}/{}", &hash[..2], &hash[2..4], hash);
    let status = request(
        address,
        "PUT",
        &format!("/project/files/{relative}?push=session-1"),
        text.as_bytes(),
    );
    assert_eq!(
        status, 400,
        "a session the server never opened was staged into"
    );

    // The refs request is refused the same way: nothing of that name staged anything, so
    // there is nothing to publish.
    let status = request(address, "PUT", "/project/refs?push=session-1", b"");
    assert_eq!(
        status, 400,
        "a name the server never answered was published"
    );

    let after = Repository::open(&server_repo).unwrap();
    assert!(
        !after.dir().join(&relative).exists(),
        "a record a refused request staged landed in the record tree"
    );
    let left = fs::read_dir(after.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(left, 0, "a refused request left a staging area behind");
}

/// A record this server cannot read is this server's failure, not the request's: the name has
/// already been checked to be a record path, so what is left is a loose file or a pack's index
/// this binary cannot read - `500`, the same answer stdio gives the same failure as an `ERR`
/// line. A name that is not a record path is the request's own mistake and stays `400`.
#[test]
fn a_record_this_server_cannot_read_is_a_server_error() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    // A directory where a loose record belongs: opening it succeeds and reading it does not, so
    // this is a read failure and not a missing record - a truncated pack or a pack written by a
    // later version fails the same way, out of `pack_index`.
    let unreadable = "objects/dd/ee/ff";
    fs::create_dir_all(repo.dir().join(unreadable)).unwrap();
    let address = serve(&root);

    let status = request(address, "GET", &format!("/project/files/{unreadable}"), b"");
    assert_eq!(
        status, 500,
        "a record this server cannot read was answered as the request's mistake"
    );

    let status = request(address, "GET", "/project/files/etc/passwd", b"");
    assert_eq!(
        status, 400,
        "a name that is not a record path was answered as this server's failure"
    );
}

/// A record the staging area will not take is this server's failure, not the request's: the
/// session was opened here and its name came back, the name is a record path, so what is left
/// is the write - `.arche/tmp` or the area it renames into - and a disk that is full, an area
/// this process may not write or a mount that went read-only all fail the same way. `400`
/// there tells the client its request was wrong (and `arche-client` does not retry a `400`),
/// which is the answer a staging area the server cannot write does not deserve; stdio says
/// `ERR` for the same failure, which is HTTP's `500`.
#[test]
fn a_record_the_staging_area_cannot_take_is_a_server_error() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);
    let session = push_session(address);
    // A directory where the record belongs: `metadata` succeeds, the write's rename onto it
    // does not, so the failure is the staging area and nothing the request asked for.
    let relative = "objects/ab/cd/ef";
    let area = repo
        .incoming_path(&session)
        .expect("the session names its staging area");
    fs::create_dir_all(area.join(relative)).unwrap();

    let (status, body) = request_with_body(
        address,
        "PUT",
        &format!("/project/files/{relative}?push={session}"),
        b"record",
    );
    assert_eq!(
        status,
        500,
        "a record the staging area could not take was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );

    // The name of a session this server never opened is still the request's own answer.
    let (status, body) = request_with_body(
        address,
        "PUT",
        "/project/files/objects/ab/cd/ef?push=made-up",
        b"record",
    );
    assert_eq!(
        status,
        400,
        "a session the server never opened was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
}

/// The per-file half of a push: the records wait in the session's staging area
/// until the refs request publishes them, so nothing is in the record trees that
/// a collection pass could collect while the client is still uploading.
#[test]
fn a_push_session_publishes_its_records_with_the_refs() {
    let source_dir = TempDir::new().unwrap();
    let source = Repository::init(source_dir.path()).unwrap();
    source.create_technical_system("app").unwrap();
    source.add_all().unwrap();
    source.commit_index("init", true).unwrap();
    let head = source.head_commit().unwrap();
    let records = record_files(source.dir())
        .unwrap()
        .into_iter()
        .map(|relative| {
            let bytes = fs::read(source.dir().join(&relative)).unwrap();
            (relative, bytes)
        })
        .collect::<Vec<_>>();
    assert!(!records.is_empty());
    drop(source);

    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let server = Repository::open(&server_repo).unwrap();
    let address = serve(&root);

    // What a client sends: the records the server does not have yet.
    let records = records
        .into_iter()
        .filter(|(relative, _)| !server.dir().join(relative).exists())
        .collect::<Vec<_>>();
    assert!(!records.is_empty());

    let session = push_session(address);
    for (relative, bytes) in &records {
        let status = request(
            address,
            "PUT",
            &format!("/project/files/{relative}?push={session}"),
            bytes,
        );
        assert_eq!(status, 200, "{relative}");
    }
    let staged = Repository::open(&server_repo).unwrap();
    for (relative, _) in &records {
        assert!(
            !staged.dir().join(relative).exists(),
            "{relative} was published before the refs arrived"
        );
    }

    let expected = server.ref_hash("refs/heads/main").unwrap().unwrap();
    let body = format!("main\t{}\t{}\t1", expected.to_hex(), head.to_hex());
    let status = request(
        address,
        "PUT",
        &format!("/project/refs?push={session}"),
        body.as_bytes(),
    );
    assert_eq!(status, 200, "the refs request failed");

    let pushed = Repository::open(&server_repo).unwrap();
    assert_eq!(pushed.ref_hash("refs/heads/main").unwrap(), Some(head));
    // The objects the client uploaded are referenced by the commit the ref
    // points at, so a collection pass keeps them even after the records moved
    // into a pack.
    pushed.gc().unwrap();
    let commit = pushed.read_commit(head).unwrap();
    for (_, object) in &commit.objects {
        pushed.read(*object).unwrap();
    }
    assert_eq!(pushed.head_commit().unwrap(), head);
}

/// The records of one upload are only its own until its refs are published: a record that
/// arrives after the `PUT refs` of the same upload is refused, and it is not written into the
/// area the publish gave up - a directory the registry no longer names would keep those bytes
/// until a sweep, while the client was answered `200` and had no way to learn that the record
/// it sent was never part of the push.
#[test]
fn a_record_that_arrives_after_the_refs_is_refused() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let address = serve(&root);

    let session = push_session(address);
    let first = "a symbol of this upload";
    let first_hash = SymbolHash::of(first).to_hex();
    let first_relative = format!(
        "symbols/{}/{}/{}",
        &first_hash[..2],
        &first_hash[2..4],
        first_hash
    );
    let status = request(
        address,
        "PUT",
        &format!("/project/files/{first_relative}?push={session}"),
        first.as_bytes(),
    );
    assert_eq!(status, 200);

    // The refs publish what the upload staged, and the session goes with them.
    let status = request(
        address,
        "PUT",
        &format!("/project/refs?push={session}"),
        b"",
    );
    assert_eq!(status, 200, "the refs of one upload failed");

    let late = "a symbol that arrived after the refs";
    let late_hash = SymbolHash::of(late).to_hex();
    let late_relative = format!(
        "symbols/{}/{}/{}",
        &late_hash[..2],
        &late_hash[2..4],
        late_hash
    );
    let status = request(
        address,
        "PUT",
        &format!("/project/files/{late_relative}?push={session}"),
        late.as_bytes(),
    );
    assert_eq!(
        status, 400,
        "a record was taken for a session that was already published"
    );

    let repo = Repository::open(&server_repo).unwrap();
    assert!(
        !repo.dir().join(&late_relative).exists(),
        "a record refused after the refs landed in the record tree"
    );
    let area = repo.incoming_path(&session).unwrap();
    assert!(
        !area.join(&late_relative).exists(),
        "a refused record was written into an area no session holds"
    );
    assert!(!area.exists(), "the area of the published session was kept");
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

/// A ref only moves to a commit the server can serve: a push that stopped
/// half-way leaves the commit or its snapshot records missing, and a ref written
/// to it anyway makes the branch unusable for every later clone.
#[test]
fn a_ref_naming_an_upload_that_never_arrived_is_refused() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let server = Repository::open(&server_repo).unwrap();
    let address = serve(&root);

    // A session that uploaded one record and then named a commit it never sent.
    // A symbol is stored under the hash of its text, so the uploaded record is
    // named after the bytes it carries: the push publishes it, and the ref that
    // follows is what this test is about.
    let session = push_session(address);
    let text = "a symbol";
    let hash = SymbolHash::of(text).to_hex();
    let relative = format!("symbols/{}/{}/{}", &hash[..2], &hash[2..4], hash);
    let status = request(
        address,
        "PUT",
        &format!("/project/files/{relative}?push={session}"),
        text.as_bytes(),
    );
    assert_eq!(status, 200);

    let expected = server.ref_hash("refs/heads/main").unwrap().unwrap();
    let missing = "ab".repeat(32);
    let body = format!("main\t{}\t{missing}\t1", expected.to_hex());
    let status = request(
        address,
        "PUT",
        &format!("/project/refs?push={session}"),
        body.as_bytes(),
    );
    assert_eq!(status, 409, "the server moved a ref to a missing commit");

    let after = Repository::open(&server_repo).unwrap();
    assert_eq!(after.ref_hash("refs/heads/main").unwrap(), Some(expected));
    let left = fs::read_dir(after.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(left, 0, "the refused push left its staging area behind");
}

/// A push decides both the record names and the bytes behind them, and a session
/// is published by the refs request that follows - including one that carries no
/// refs at all. A record whose content is not what its name says must therefore be
/// refused at publish time, or one upload replaces a record the server already
/// serves with bytes nothing can read.
#[test]
fn a_pushed_record_whose_content_its_name_does_not_describe_is_refused() {
    let root = TempDir::new().unwrap();
    let server_repo = root.path().join("project");
    Repository::init(&server_repo).unwrap();
    let server = Repository::open(&server_repo).unwrap();
    let address = serve(&root);

    // A record the server holds and serves: an object of the commit that is here.
    let hash = server.find_by_qname("technical").unwrap();
    let hex = hash.0.to_hex();
    let relative = format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    let good = server.record_bytes(&relative).unwrap().unwrap();

    let session = push_session(address);
    let status = request(
        address,
        "PUT",
        &format!("/project/files/{relative}?push={session}"),
        b"DSO2\x01\x00 not this object",
    );
    assert_eq!(status, 200);

    // An empty refs request publishes what the session staged.
    let status = request(
        address,
        "PUT",
        &format!("/project/refs?push={session}"),
        b"",
    );
    assert_eq!(
        status, 409,
        "a record that is not what its name says was published"
    );

    let after = Repository::open(&server_repo).unwrap();
    assert_eq!(after.record_bytes(&relative).unwrap().unwrap(), good);
    assert!(after.read(hash).is_ok());
    let left = fs::read_dir(after.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(left, 0, "the refused push left its staging area behind");
}

/// A body is read by the `Content-Length` the client declared, so a request that
/// sends less has to be answered rather than indexed.
#[test]
fn a_body_shorter_than_its_content_length_is_a_bad_request() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "PUT /project/comments HTTP/1.1\r\nHost: test\r\nContent-Length: 40\r\n\r\n"
    )
    .unwrap();
    stream.write_all(b"not enough").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(
        line.starts_with("HTTP/1.1 400"),
        "the server answered {line:?} instead of refusing the request"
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

/// One request, one connection: the status code and the body of the answer.
fn request_with_body(address: SocketAddr, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header
            .to_ascii_lowercase()
            .strip_prefix("content-length:")
            .map(str::trim)
            .and_then(|value| value.parse().ok())
        {
            length = value;
        }
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes).unwrap();
    (status, bytes)
}

/// A branch the repository does not have is an answer about the branch, not a
/// server failure. A `500` there is indistinguishable from a real fault, and a
/// client that reads a failed scoped listing as "an older server, ask for
/// everything" would transfer the whole repository for a pull of a branch that was
/// never pushed.
#[test]
fn a_branch_listing_for_a_missing_branch_answers_not_found() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    let (status, body) =
        request_with_body(address, "GET", "/project/files?branch=never-pushed", b"");
    assert_eq!(
        status, 404,
        "a branch the repository does not have was answered as a server failure"
    );
    assert_eq!(
        body,
        arche_core::protocol::BRANCH_NOT_FOUND.as_bytes(),
        "the answer does not say which \"not found\" it is"
    );

    // The same answer for the page a paging client asks for: a branch that
    // disappears before its record listing is asked for - Foundry deletes one after
    // every merge - is "nothing of it to carry", not a failed request.
    let (status, body) = request_with_body(
        address,
        "GET",
        "/project/files?branch=never-pushed&after=",
        b"",
    );
    assert_eq!(
        status, 404,
        "a page of a listing of a missing branch was answered as a server failure"
    );
    assert_eq!(body, arche_core::protocol::BRANCH_NOT_FOUND.as_bytes());

    let (status, _) = request_with_body(address, "GET", "/project/files?branch=main", b"");
    assert_eq!(status, 200, "a branch the repository has was not listed");
}

/// A branch name is a query value as well as a ref segment: `&`, `=`, `#` and `%`
/// are legal in one and mean something in a URL. The name crosses the wire
/// percent-encoded and the route decodes it, so the listing is about the branch
/// that was asked for. A route that concatenated the raw text instead would answer
/// about another branch, and a `#` would turn the rest of the query - `after=`
/// included - into a fragment the server never reads.
#[test]
fn a_branch_whose_name_holds_a_query_character_is_listed_under_its_encoded_name() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    repo.set_ref("refs/heads/a&b", head).unwrap();
    repo.set_ref("refs/heads/feat#x", head).unwrap();
    let hex = head.to_hex();
    let commit_path = format!("commits/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    drop(repo);
    let address = serve(&root);

    // `%26` is `&`: this asks about the branch `a&b`.
    let (status, body) = request_with_body(address, "GET", "/project/files?branch=a%26b", b"");
    assert_eq!(status, 200, "an encoded branch name was not listed");
    assert!(
        String::from_utf8(body)
            .unwrap()
            .lines()
            .any(|line| line == commit_path),
        "the listing of a branch named a&b did not name its commit"
    );

    // `%23` is `#`: the parameters behind the name are part of the request.
    let (status, body) =
        request_with_body(address, "GET", "/project/files?branch=feat%23x&after=", b"");
    assert_eq!(
        status, 200,
        "a branch named feat#x lost the parameters that follow it"
    );
    assert!(
        String::from_utf8(body)
            .unwrap()
            .lines()
            .any(|line| line == commit_path),
        "the page of a branch named feat#x did not name its commit"
    );

    // The raw form names a different branch, which is why the name is encoded:
    // `branch=a` is not a branch here, so this is "no such branch" rather than a
    // listing of somebody else's branch.
    let (status, body) = request_with_body(address, "GET", "/project/files?branch=a&b", b"");
    assert_eq!(status, 404, "a raw `&` in the name listed some branch");
    assert_eq!(body, arche_core::protocol::BRANCH_NOT_FOUND.as_bytes());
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

/// A proxy in front of `upstream` that records the path of every request, so a test
/// can see what a transfer actually carried.
fn counting_proxy(upstream: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let recorded = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { break };
            let recorded = Arc::clone(&recorded);
            thread::spawn(move || {
                // The head is read a byte at a time: what follows it is the body,
                // and that goes to the server as it arrives.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match client.read(&mut byte) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => head.push(byte[0]),
                    }
                }
                if let Some(path) = String::from_utf8_lossy(&head).split_whitespace().nth(1) {
                    recorded.lock().unwrap().push(path.to_owned());
                }
                let Ok(mut server) = TcpStream::connect(upstream) else {
                    return;
                };
                if server.write_all(&head).is_err() {
                    return;
                }
                let mut upload = client.try_clone().unwrap();
                let mut download = server.try_clone().unwrap();
                let forward = thread::spawn(move || {
                    let _ = std::io::copy(&mut upload, &mut server);
                    let _ = server.shutdown(Shutdown::Write);
                });
                let _ = std::io::copy(&mut download, &mut client);
                let _ = client.shutdown(Shutdown::Write);
                let _ = forward.join();
            });
        }
    });
    (address, seen)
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

/// A listing names every record the repository can serve, so it is not answered
/// in one body whose size belongs to the repository: a request with a cursor is
/// answered with the names after it and a marker that says whether the listing
/// goes on. Without the cursor - the request a client that does not page sends -
/// the whole listing comes back, as before.
#[test]
fn a_listing_answered_with_a_cursor_names_what_comes_after_it() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);
    let address = serve(&root);

    let (status, whole) = request_with_body(address, "GET", "/project/files", b"");
    assert_eq!(status, 200);
    let whole = String::from_utf8(whole).unwrap();
    let names = whole.lines().map(str::to_owned).collect::<Vec<_>>();
    assert!(
        names.len() > 2,
        "the listing named too little to page: {names:?}"
    );
    assert!(
        !whole.contains("MORE ") && !whole.contains("END"),
        "a request without a cursor was answered as a page: {whole:?}"
    );

    // The first page: every name, and a marker that it is the last of them.
    let (status, body) = request_with_body(address, "GET", "/project/files?after=", b"");
    assert_eq!(status, 200);
    let body = String::from_utf8(body).unwrap();
    assert_eq!(
        body,
        format!("{whole}END\n"),
        "the first page was not the listing itself"
    );

    // A page after the first name carries the rest of the names and no more.
    let first = &names[0];
    let (status, body) = request_with_body(
        address,
        "GET",
        &format!("/project/files?after={first}"),
        b"",
    );
    assert_eq!(status, 200);
    let body = String::from_utf8(body).unwrap();
    let paged = body
        .lines()
        .take_while(|line| *line != "END")
        .collect::<Vec<_>>();
    assert_eq!(paged, names[1..], "a page did not carry the names after it");
    assert!(body.ends_with("END\n"), "{body:?}");

    // Past the last name there is nothing left to name.
    let last = names.last().unwrap();
    let (status, body) =
        request_with_body(address, "GET", &format!("/project/files?after={last}"), b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(body).unwrap(), "END\n");
}

/// The ref listing is what a fetch starts from, and a branch another client
/// deletes while the listing is made must not fail it: the answer is the branches
/// that are there, and the transfer goes on.
#[test]
fn a_ref_listing_does_not_fail_on_a_branch_that_is_gone() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    // An entry whose file is already gone: the ref another process deleted after
    // the directory was read.
    std::os::unix::fs::symlink("removed", repo.dir().join("refs/heads/vanished")).unwrap();
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        format!("main\t{}\n", head.to_hex()),
        "a ref that is gone failed the listing"
    );
}

/// A server started with options of the test's own choosing, on a listener it made.
fn serve_with(options: ServerOptions) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let _ = serve_with_listener(&options, listener);
    });
    address
}

/// The number of connections a server serves at once is the server's, not the peer's:
/// the second connection over the limit is answered with `503` and closed instead of
/// getting a thread of its own. Without the limit, a peer that opens connections and
/// sends nothing holds one thread and one buffer each until the process runs out of fds
/// or threads, and then no request at all is accepted.
#[test]
fn a_connection_over_the_limit_is_refused() {
    let root = TempDir::new().unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .max_connections(1),
    );

    // The first connection says nothing at all: it is counted because it is open.
    let held = TcpStream::connect(address).unwrap();
    // Give the server time to accept it, so the second connect is judged against a
    // connection that is being served.
    thread::sleep(Duration::from_millis(300));

    let second = TcpStream::connect(address).unwrap();
    second
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut answer = String::new();
    BufReader::new(second).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 503"),
        "a connection over the limit was not refused: {answer:?}"
    );
    drop(held);
}

/// A peer that stops sending mid-header is given up by the connection's timeout, and the
/// answer says the request never became one. `MAX_REQUEST_HEADERS` bounds how much a
/// connection may send; the timeout bounds how long it may take, which is what keeps one
/// silent connection from holding a thread of the process for ever.
#[test]
fn a_connection_that_stops_sending_is_given_up() {
    let root = TempDir::new().unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .io_timeout(Duration::from_millis(200)),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"GET /repos HTTP/1.1\r\nHost: test\r\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 400"),
        "a stalled request was not answered: {answer:?}"
    );
}

/// The token is judged on the head, before the body it declares is read: a peer without
/// the token must not make the process hold a body it sized - a slow or absent body would
/// otherwise hold a thread and its buffer for the connection timeout, which is how an
/// unauthenticated peer reached the limits that bound the body in the first place.
#[test]
fn a_request_without_the_token_is_refused_before_its_body_is_read() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .token(Some("secret".to_owned())),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // A head that declares a body which is never sent: the answer has to be the token
    // check, not a body that never finished arriving.
    stream
        .write_all(b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 1000000\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 401"),
        "the token was checked after the body: {answer:?}"
    );
}

/// One request may take one bounded amount of time, and the bound is the request's, not
/// each read's: a peer that sends one byte inside every read window never trips the
/// per-operation timeout, and without a deadline it would hold a thread - and the share of
/// the process's body budget its request counted - for as long as it liked. What it gets
/// instead is the answer that its request never became one.
#[test]
fn a_request_that_trickles_past_the_deadline_is_given_up() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            // One read may wait far longer than the whole request may take, so what ends
            // the request is the deadline and not a stalled read.
            .io_timeout(Duration::from_secs(5))
            .request_timeout(Duration::from_millis(500)),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 1000\r\n\r\n")
        .unwrap();
    // One byte every 100 ms: inside every read window, and far past the deadline.
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(100));
        if stream.write_all(b"x").is_err() {
            break;
        }
    }
    let mut answer = String::new();
    let mut body = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut answer).unwrap();
    reader.read_to_string(&mut body).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 400"),
        "a request that never finished was not given up: {answer:?}"
    );
    assert!(
        body.contains("took longer than"),
        "the answer does not say the request ran out of time: {body:?}"
    );
}

/// An answer is part of the request's time, so a peer that reads it slowly cannot hold a
/// connection slot for as long as it likes: `MAX_CONNECTIONS` bounds how many peers are
/// served at once and says nothing about for how long, and a peer that reads a few bytes
/// inside each write window never trips the per-write timeout. What it does hold is the
/// answer for as long as the request had left, and then the slot goes to the next peer -
/// which is the difference between a slow peer and a server that has no room for anybody.
#[test]
fn an_answer_that_is_read_too_slowly_gives_its_connection_back() {
    // One record larger than the socket buffers: past them the answer waits on the peer,
    // which is where a reader that is too slow is seen.
    const RECORD: usize = 32 * 1024 * 1024;

    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    fs::create_dir_all(repo.dir().join("packs")).unwrap();
    fs::write(repo.dir().join("packs").join("big.pack"), vec![0u8; RECORD]).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            // One write may wait far longer than the whole request may take, so what ends
            // the answer is its deadline and not a stalled write.
            .io_timeout(Duration::from_secs(30))
            .request_timeout(Duration::from_millis(300))
            .max_connections(1),
    );

    let mut slow = TcpStream::connect(address).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    slow.write_all(b"GET /project/files/packs/big.pack HTTP/1.1\r\nHost: test\r\n\r\n")
        .unwrap();
    // The peer reads a little of the answer inside each write window, so every write the
    // server makes fits its own timeout and nothing but the answer's time ends it.
    let reading = Arc::new(AtomicBool::new(true));
    let mut reader_stream = slow.try_clone().unwrap();
    let peer_still_reading = Arc::clone(&reading);
    let reader = thread::spawn(move || {
        let mut chunk = [0u8; 64];
        while peer_still_reading.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            match reader_stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    });

    // There is one slot, and it is held by that answer, so a second request is served only
    // once the answer has been given up.
    let started = Instant::now();
    let mut served = false;
    while started.elapsed() < Duration::from_secs(5) {
        if request(address, "GET", "/repos", b"") == 200 {
            served = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let _ = slow.shutdown(Shutdown::Both);
    reading.store(false, Ordering::Relaxed);
    reader.join().unwrap();
    assert!(
        served,
        "an answer that was read slowly kept the only connection slot there was"
    );
}

/// What the process holds is the body bytes that arrived, not the body bytes a peer said
/// would arrive: peers that declare the largest body there is and then send nothing must
/// not take the budget of the requests that do carry one. A count taken from the declared
/// length let two of them take the whole budget - every push after them was answered
/// `503`, for as long as they kept their connections open.
#[test]
fn a_declared_body_that_was_not_sent_does_not_take_the_budget() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .io_timeout(Duration::from_secs(10))
            .request_timeout(Duration::from_secs(30)),
    );

    // Three peers that declare a whole bundle each and send none of it.
    let declared = (0..3)
        .map(|_| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream
                .write_all(
                    b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 134217728\r\n\r\n",
                )
                .unwrap();
            stream
        })
        .collect::<Vec<_>>();
    // Give the server time to accept them and read their heads.
    thread::sleep(Duration::from_millis(300));

    // A request that does carry a body is served: the budget the peers declared is not
    // held by anyone.
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"PUT /project/comments HTTP/1.1\r\nHost: test\r\nContent-Length: 1\r\n\r\nx")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        !answer.starts_with("HTTP/1.1 503"),
        "the budget was taken by bodies that were declared and never sent: {answer:?}"
    );
    drop(declared);
}

/// A repository name is a path segment under the serve root and one line of the list
/// `GET /repos` answers, and it comes from a query parameter: a name that is neither is
/// refused where it would become a path. An empty name or `.` is the root itself - which
/// would put a `.arche` where the server's own directories are - and a name holding a line
/// break is two repositories in a list that holds one per line.
#[test]
fn a_repository_name_that_is_not_one_path_segment_is_refused() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    for query in [
        "name=",
        "name=.",
        "name=..",
        "name=a%0Ab",
        "name=..%2Fescape",
        "name=a%2Fb",
    ] {
        let (status, body) = request_with_body(address, "POST", &format!("/repos?{query}"), b"");
        assert_eq!(
            status,
            400,
            "POST /repos?{query} was not refused: {}",
            String::from_utf8_lossy(&body)
        );
    }
    assert!(
        !root.path().join(".arche").exists(),
        "a refused name initialised the serve root as a repository"
    );

    let (status, _) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(status, 201, "a valid name was refused");
    assert!(root.path().join("project").join(".arche").is_dir());
}

/// Creating a name that is already taken is the request's answer, not this server's failure.
///
/// `POST /repos` answers what `arche init` answers - `already exists` - for every name it
/// may not fill: a repository, a claim another initialisation is filling right now, and a
/// path that is not a directory. A `500` for that is indistinguishable from a server fault,
/// so a creation retried after a lost answer, a preparation step run twice and two peers
/// creating the same name all read the wrong thing: one says "broken", the other says
/// "busy", and neither says "this name is taken".
#[test]
fn creating_a_repository_name_that_is_taken_is_a_conflict() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    let (status, _) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(status, 201, "a fresh name was refused");

    // The second creation is the same request as the first: the name is taken, and the
    // repository behind it is the one the first created.
    let (status, body) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(
        status,
        409,
        "creating a taken name was not answered as a conflict: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body).contains("already exists"),
        "the answer did not say the name is taken: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        Repository::open(root.path().join("project")).is_ok(),
        "the repository the first creation published was disturbed by the second"
    );
    // What the listing names is still one repository, and it is one a request can read.
    let (status, listing) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&listing), "project");
    let (status, _) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200);
}

/// A repository name in the request path is a path segment and one line of the listing, so
/// a name this server would not create is not one it addresses: the request is refused
/// before it becomes a path, and it is refused as the request's fault. A `500` there is
/// indistinguishable from a real fault - a client reads only `404` as an answer about a
/// name - so a remote configured with such a name would look like a failing server.
#[test]
fn a_repository_name_in_the_path_that_is_not_one_segment_is_refused() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    for path in ["/", "/.", "/../project/refs", "/a\u{1}b/refs"] {
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            400,
            "GET {path} was not refused as a bad request: {}",
            String::from_utf8_lossy(&body)
        );
    }
    assert!(
        !root.path().join(".arche").exists(),
        "a refused name named the serve root"
    );

    let (status, _) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200, "a name this server would create was refused");
}

/// The list is one name per line, so a directory under the root that does not name one
/// repository is left out of it: a name written by a version that took anything would
/// otherwise be read as two repositories, one of which does not exist, by every client that
/// walks the list.
#[test]
fn a_repository_listing_names_one_repository_per_line() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    // What an older version could have left behind: a directory whose name is two lines.
    let odd = root.path().join("first\nsecond");
    Repository::init(&odd).unwrap();
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named a directory that is not one repository"
    );
}

/// A repository name the listing cannot spell is not a repository any request opens: the
/// first segment of a request path is decoded to UTF-8, so a directory whose name is not
/// UTF-8 cannot be named by a request at all. Naming it after replacing its bytes with
/// U+FFFD (`to_string_lossy`) would offer a repository that answers `500` to every request
/// for it - "this name is not here" dressed up as a broken server - so the listing leaves it
/// out instead.
#[cfg(unix)]
#[test]
fn a_repository_listing_leaves_out_a_name_no_request_can_spell() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    // A name a filesystem accepts and this protocol cannot carry: no percent-encoded path
    // segment decodes to it, because the decoder answers UTF-8.
    let odd = root.path().join(OsStr::from_bytes(b"caf\xe9"));
    Repository::init(&odd).unwrap();
    assert!(
        odd.join(".arche").is_dir(),
        "the repository with the odd name is not there"
    );
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named a repository no request can address"
    );
}

/// The name a request path carries is decoded the way the `?name=` of `POST /repos` is, so
/// what one creates is what the other addresses. A space and a `?` travel as `%20` and `%3F`
/// in a path - a segment read as it stands would name the repository before the character, a
/// different repository, whose refs the request would answer - and a segment that is not
/// valid percent-encoding names no repository at all instead of some other one.
#[test]
fn a_repository_name_in_the_path_is_the_name_the_query_created() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    for (query, path, directory) in [
        ("name=a%20b", "/a%20b/refs", "a b"),
        ("name=a%3Fb", "/a%3Fb/refs", "a?b"),
        (
            "name=%E7%94%A8%E6%88%B7",
            "/%E7%94%A8%E6%88%B7/refs",
            "用户",
        ),
    ] {
        let (status, body) = request_with_body(address, "POST", &format!("/repos?{query}"), b"");
        assert_eq!(
            status,
            201,
            "POST /repos?{query} was refused: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            root.path().join(directory).join(".arche").is_dir(),
            "the query created no repository named {directory:?}"
        );
        // Nothing under the root is named by a prefix of that name, so a request read as
        // the segment as it stands would be answered as a repository that is not there.
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            200,
            "GET {path} did not reach the repository the query created: {}",
            String::from_utf8_lossy(&body)
        );
    }

    // The listing names the repository, and it names it as a path decodes to it.
    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(body).unwrap(), "a b\na?b\n用户");

    for path in ["/a%zzb/refs", "/a%2/refs"] {
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            400,
            "GET {path} was not refused as a badly encoded name: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

/// A listing offers what a request for it can read, so a directory an initialisation
/// claimed and never filled - what a killed `arche init` or `arche clone` leaves - is not
/// one of them: every request for it answers "there is no repository under this name", so a
/// client that took the name from the listing would see a repository it cannot use.
#[test]
fn a_repository_listing_leaves_out_an_initialisation_that_never_finished() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let half = root.path().join("half");
    fs::create_dir_all(half.join(".arche")).unwrap();
    fs::write(half.join(".arche").join("init.lock"), b"").unwrap();
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named an initialisation that never finished"
    );

    // It is what the listing leaves out, not a repository: a request for it is answered as
    // the name it is - no repository here - which is why offering it would offer nothing a
    // client could use.
    let (status, _) = request_with_body(address, "GET", "/half/refs", b"");
    assert_eq!(status, 404);
}

/// A name that names no repository is the request's answer, not this server's failure: the
/// `.arche` is not there at all (a remote spelled wrong, a project whose directory is named
/// something else), or it is the claim a killed `arche init` / `arche clone` left. Every
/// route for that name answers `404` with the sentence that says which of the two it is,
/// because reading `500` - "this server is broken" - for a misspelt remote points an
/// operator at the wrong end. A `.arche` that is there and cannot be read is the server's
/// own failure and stays `500`.
#[test]
fn a_request_for_a_repository_that_is_not_there_is_not_found() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    // No directory under the root carries any of these names.
    for (method, path) in [
        ("GET", "/typo/refs"),
        ("GET", "/typo/source"),
        ("GET", "/typo/comments"),
        ("PUT", "/typo/refs"),
        ("GET", "/typo/files"),
        ("GET", "/typo/files/objects/aa/bb/cc"),
        ("PUT", "/typo/files/objects/aa/bb/cc"),
        ("POST", "/typo/push-session"),
        ("POST", "/typo/push"),
    ] {
        let (status, body) = request_with_body(address, method, path, b"");
        assert_eq!(
            status,
            404,
            "{method} {path} answered {status}: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            String::from_utf8_lossy(&body).contains("is not an Arche repository"),
            "{method} {path} did not say there is no repository here: {}",
            String::from_utf8_lossy(&body)
        );
    }

    // An initialisation a killed `arche init` left is no more a repository: the same `404`,
    // with the sentence that names the step which fills it.
    let half = root.path().join("half");
    fs::create_dir_all(half.join(".arche")).unwrap();
    fs::write(half.join(".arche").join("init.lock"), b"").unwrap();
    let (status, body) = request_with_body(address, "GET", "/half/refs", b"");
    assert_eq!(
        status,
        404,
        "an unfinished initialisation was answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body).contains("never finished"),
        "the answer does not say what the directory is: {}",
        String::from_utf8_lossy(&body)
    );

    // A repository that is there and cannot be read is this server failing to do what the
    // request asked for: the journal of a refs transaction that is not a file is what a
    // damaged or half-written `.arche` looks like from `Repository::open`.
    let damaged = root.path().join("damaged");
    Repository::init(&damaged).unwrap();
    fs::create_dir(damaged.join(".arche").join("refs.transaction")).unwrap();
    let (status, body) = request_with_body(address, "GET", "/damaged/refs", b"");
    assert_eq!(
        status,
        500,
        "a repository that cannot be read was answered {status}: {}",
        String::from_utf8_lossy(&body)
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
