//! What the server answers when a request is wrong: the status code and the body it carries.

mod common;

use common::*;

use std::io::{BufRead, BufReader, Write};

use std::fs;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;

use arche_core::pack::{PushBundle, encode_bundle};
use arche_core::protocol::record_files;
use arche_core::{Repository, SymbolHash};
use arche_server::{ServerOptions, serve_with_listener};
use tempfile::TempDir;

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
    // An upper bound on the sessions this test opens: the step below only needs a number no
    // server passes, so the table's own `MAX_PUSH_SESSIONS` stays the number that is
    // enforced.
    const MOST_SESSIONS_THE_TEST_OPENS: usize = 4096;
    // Open sessions until the table refuses one: what is being read is the answer to that
    // refusal, not the number the table happens to hold.
    let mut refusal = None;
    for _ in 0..(MOST_SESSIONS_THE_TEST_OPENS + 1) {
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
        request_with(address, "PUT", "/project/refs", body.as_bytes(), None).0,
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
        )
        .0,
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

/// A `?push=` value that is not valid percent-encoding is the request's own mistake, and it
/// is answered as one on every route that reads the parameter. It used to be read as "no
/// `push` parameter at all", so a `PUT refs` with a misspelt value was a push with no
/// session - the refs moved while every record the client had uploaded stayed unpublished -
/// and the same value on a record write was answered "you need a session", which sent the
/// client to add the parameter it already carried. A name this server never opened is a
/// different request and keeps its own answer.
#[test]
fn a_push_session_name_that_is_not_valid_encoding_is_the_requests_mistake() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    for (method, path) in [
        ("PUT", "/project/refs?push=%ZZ"),
        ("PUT", "/project/files/objects/aa/bb/cc?push=%ZZ"),
    ] {
        let (status, body) = request_with_body(address, method, path, b"refs/heads/topic 0\n");
        let body = String::from_utf8_lossy(&body);
        assert_eq!(
            status, 400,
            "{method} {path} was not refused as a malformed request: {body}"
        );
        assert!(
            body.contains("query parameter push is not correctly encoded"),
            "{method} {path} does not say what is wrong with the parameter: {body}"
        );
    }

    // The name that is correctly encoded and unknown is still the "no such session" answer,
    // not the encoding one.
    let (status, body) = request_with_body(
        address,
        "PUT",
        "/project/refs?push=never-opened",
        b"refs/heads/topic 0\n",
    );
    let body = String::from_utf8_lossy(&body);
    assert_eq!(status, 400, "an unknown session was not refused: {body}");
    assert!(
        body.contains("no push session"),
        "an unknown session was answered as something else: {body}"
    );
}
