use std::fs;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use arche_core::pack::{PushBundle, RefCommand, decode_bundle, encode_bundle};
use arche_core::{CommitHash, Repository};

use crate::answers::{
    CommentsAnswer, ListingAnswer, ListingRequest, RecordAnswer, RefListing, comments_with,
    listing_with, record_with, ref_listing_with,
};
use crate::body::{HeldBytes, MAX_ANSWER_BODY, MAX_IN_FLIGHT_ANSWERS};
use crate::http::{Deadline, write_response};
use crate::options::ServerOptions;
use crate::push::{MAX_REF_UPDATES, Push, PushPolicy, RefUpdates};
use crate::routes::{Answer, Ask, Repositories, answer};
use crate::session::PushSessions;
use crate::stdio::{StdioIdentity, run_stdio};

/// A session a client stopped addressing has to be given up by the server on
/// its own: the client that abandoned it never makes another request, so an
/// expiry that only runs when a request arrives keeps the area - and the lease
/// that tells a sweep its owner is still there - for the life of the process.
#[test]
fn a_session_past_its_deadline_is_given_up_without_another_request() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let sessions = PushSessions::with_idle(Duration::from_millis(50));

    let area = sessions.open(&repo).unwrap();
    sessions
        .stage(&repo, &area, "symbols/aa/bb/cc", b"symbol")
        .unwrap();
    let path = repo.incoming_path(&area).unwrap();
    let lease = path.with_extension("lock");
    assert!(path.is_dir());
    assert!(lease.is_file());

    let deadline = Instant::now() + Duration::from_secs(10);
    while (path.exists() || lease.exists()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!path.exists(), "the abandoned area was kept");
    assert!(!lease.exists(), "the abandoned lease was kept");
    assert!(sessions.lock().is_empty(), "the session was kept");
}

/// The whole-listing form is answered only while it fits one answer's budget, and
/// the page form answers the same names under the same budget: a listing whose size
/// is the repository's size is the one thing an answer must not be, so a client that
/// asks for it whole is refused and told to page instead of being sent it.
#[test]
fn a_listing_that_does_not_fit_one_answer_is_refused_whole() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.intern("a symbol a listing names").unwrap();

    let whole = listing_with(&repo, None, ListingRequest::Whole, 1).unwrap();
    assert!(
        matches!(whole, ListingAnswer::TooLarge),
        "a listing larger than the budget was answered whole"
    );

    // The same listing, asked for one page at a time, is answered under the same
    // budget: a page always carries at least one name, and the cursor moves.
    let page = listing_with(&repo, None, ListingRequest::Page { after: None }, 1).unwrap();
    let ListingAnswer::Page(body) = page else {
        panic!("a page was not answered as one");
    };
    assert!(body.starts_with("commits/"), "{body:?}");
    assert!(body.contains("\nMORE commits/"), "{body:?}");
}

/// A record is not one request's worth of bytes: it can be a pack, which is a record set, and
/// how large that is belongs to the repository. So a record is read a piece at a time, and each
/// piece is counted against the room the process has for answers before it becomes part of the
/// answer - a record past what one answer may carry is refused, and one the process has no room
/// for right now is answered "busy, again". In both cases the read stops at the piece that did
/// it, instead of the repository's size becoming an allocation the process did not account for.
#[test]
fn a_record_is_read_against_the_room_and_the_bound_of_one_answer() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let relative = "symbols/aa/bb/cc";
    let path = repo.dir().join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Two pieces of a record, written as a loose record: what a `GET files/<record>` reads.
    let payload = vec![b's'; 128 * 1024];
    fs::write(&path, &payload).unwrap();

    // An answer may carry less than the record holds: refused, and nothing of it is left in
    // the process.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    assert!(
        matches!(
            record_with(&repo, relative, &room, 1024).unwrap(),
            RecordAnswer::TooLarge
        ),
        "a record larger than one answer may be was answered"
    );

    // The process has no room for an answer of that size right now: "busy", which is a request
    // that can be sent again unchanged.
    let full = Arc::new(HeldBytes::new(1024));
    assert!(
        matches!(
            record_with(&repo, relative, &full, MAX_ANSWER_BODY).unwrap(),
            RecordAnswer::Busy
        ),
        "a record was read with no room for it"
    );

    // What fits is answered, and the room it took is given back when the answer it belongs to
    // is dropped - not when the route that made it returned.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let RecordAnswer::Body(body) = record_with(&repo, relative, &room, MAX_ANSWER_BODY).unwrap()
    else {
        panic!("a record that fits one answer was not answered");
    };
    assert_eq!(body.as_bytes(), payload.as_slice());
    drop(body);
    let mut whole_room_again = room.watch();
    assert!(
        whole_room_again.count(MAX_IN_FLIGHT_ANSWERS),
        "the room the answer took was not given back"
    );
}

/// How many branches a repository names is the repository's size, so the ref listing is built
/// against the same room and the same bound a record is read against: a repository past either
/// is refused - with the one sentence both transports answer with - instead of the process
/// holding a listing whose size belongs to the repository.
#[test]
fn a_ref_listing_is_built_against_the_room_and_the_bound_of_one_answer() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    repo.set_ref("refs/heads/main", head).unwrap();
    repo.set_ref("refs/heads/feature", head).unwrap();

    // One answer may carry less than the lines of two branches take.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    assert!(
        matches!(
            ref_listing_with(&repo, &room, 1).unwrap(),
            RefListing::TooLarge
        ),
        "a ref listing larger than one answer may be was answered"
    );

    // The process has no room for it: the same answer a record that does not fit gets.
    let full = Arc::new(HeldBytes::new(1));
    assert!(
        matches!(
            ref_listing_with(&repo, &full, MAX_ANSWER_BODY).unwrap(),
            RefListing::Busy
        ),
        "a ref listing was built with no room for it"
    );

    // The listing itself is the lines of the branches, and it is answered while it fits.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let RefListing::Body(body) = ref_listing_with(&repo, &room, MAX_ANSWER_BODY).unwrap() else {
        panic!("a ref listing that fits one answer was not answered");
    };
    let lines = String::from_utf8(body.as_bytes().to_vec()).unwrap();
    assert_eq!(lines.lines().count(), 2, "{lines:?}");
    assert!(
        lines.starts_with("feature\t") || lines.starts_with("main\t"),
        "{lines:?}"
    );
}

/// A comment store travels whole, so how large the answer is belongs to the store and not to the
/// request: a table past what one answer may carry is refused, one the process has no room for is
/// "busy, again", and what fits is the store's own table, counted against the room until the
/// answer it belongs to is dropped.
#[test]
fn a_comment_store_is_answered_against_the_room_and_the_bound_of_one_answer() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.comment_add("technical/app", "a comment the store carries")
        .unwrap();
    let table = repo.export_comments().unwrap();

    // One answer may carry less than the table is.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    assert!(
        matches!(
            comments_with(table.clone(), &room, 1),
            CommentsAnswer::TooLarge
        ),
        "a comment store larger than one answer may be was answered"
    );

    // The process has no room for it: the same answer a record that does not fit gets, and the
    // table is the store's own, so nothing was truncated.
    let full = Arc::new(HeldBytes::new(1));
    assert!(
        matches!(
            comments_with(table.clone(), &full, MAX_ANSWER_BODY),
            CommentsAnswer::Busy
        ),
        "a comment store was answered with no room for it"
    );

    // What fits is the store's table, and the room it took comes back when the answer is
    // dropped - not when the route that made it returned.
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let CommentsAnswer::Body(body) = comments_with(table.clone(), &room, MAX_ANSWER_BODY) else {
        panic!("a comment store that fits one answer was not answered");
    };
    assert_eq!(body.as_bytes(), table.as_slice());
    drop(body);
    let mut whole_room_again = room.watch();
    assert!(
        whole_room_again.count(MAX_IN_FLIGHT_ANSWERS),
        "the room the answer took was not given back"
    );
}

/// The comment store is one answer on both transports: what stdio writes for `COMMENTS` and for
/// `COMMENTS <len>` is the table the same rule answers with, framed the way this transport frames
/// an answer - not a whole table written out because a session happens to build it in memory
/// anyway.
#[test]
fn a_stdio_session_answers_a_comment_store_the_way_the_rule_does() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("app")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.comment_add("technical/app", "a comment the store carries")
        .unwrap();
    let table = repo.export_comments().unwrap();

    // `COMMENTS`: this repository's table, after the length that frames it.
    let answered = stdio_session_bytes(
        &root.path().join("app"),
        StdioIdentity::Admin,
        b"COMMENTS\n",
    );
    let (answered_table, declared) = a_comment_store_answer(&answered);
    assert_eq!(
        declared,
        answered_table.len(),
        "the length line does not say how much followed it"
    );
    assert_eq!(
        answered_table,
        table.as_slice(),
        "the session answered something other than the store's own table"
    );

    // `COMMENTS <len>`: the table the store merged it into, under the same rule and the same
    // framing - so both commands that answer with a table answer it the same way.
    // The declared length frames the rest of the stream, so nothing follows the table.
    let mut script = format!("COMMENTS {}\n", table.len()).into_bytes();
    script.extend_from_slice(&table);
    let answered = stdio_session_bytes(&root.path().join("app"), StdioIdentity::Admin, &script);
    let (answered_table, declared) = a_comment_store_answer(&answered);
    assert_eq!(
        declared,
        answered_table.len(),
        "the length line does not say how much followed it"
    );
    assert_eq!(
        answered_table,
        repo.export_comments().unwrap().as_slice(),
        "the session answered something other than the table it merged into"
    );

    // The same table over HTTP: `GET <repo>/comments` answers what the session answered, because
    // the rule is one (`crate::answers::comments_answer`) and both transports reach it - the
    // framing is the only part that differs.
    let repositories = Repositories::new(
        root.path().to_path_buf(),
        Arc::new(PushSessions::with_idle(Duration::from_secs(60))),
        Arc::from([String::from("main")]),
    );
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let Answer::Body(body) = answer(
        &repositories,
        &Ask {
            method: "GET",
            path: "/app/comments",
            body: &[],
            admin: true,
            answers: &room,
        },
    )
    .unwrap() else {
        panic!("HTTP did not answer the comment store with a body");
    };
    assert_eq!(
        body.as_bytes(),
        answered_table,
        "the two transports answered one comment store differently"
    );
}

/// A push is committed in one place, and both transports reach it: the HTTP and
/// stdio commands differ in what they decode, not in what they do. The test that
/// pins the shared step is the value it builds - one ref update per ref the client
/// asked for, refused when it names more than a push may carry.
#[test]
fn a_push_is_as_many_refs_as_the_client_named_and_no_more() {
    let zero = "0".repeat(64);
    let first = "1".repeat(64);
    let second = "2".repeat(64);
    let mut refs = RefUpdates::default();
    refs.line(&format!("main\t{zero}\t{first}\t0"));
    refs.line("not a ref line");
    // A non-zero expectation is the value the client last saw the ref at.
    refs.line(&format!("feature/x\t{first}\t{second}\t1"));
    let updates = refs.finish().unwrap();
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0].0, "refs/heads/main");
    assert_eq!(updates[0].1, None, "a zero expectation is no expectation");
    assert!(updates[1].1.is_some());
    assert!(updates[1].3, "the force flag was lost");

    let mut too_many = RefUpdates::default();
    let line = format!("main\t{zero}\t{first}\t0");
    for _ in 0..=MAX_REF_UPDATES {
        too_many.line(&line);
    }
    assert!(
        too_many.finish().is_err(),
        "a push carried more ref updates than one push may"
    );
}

/// How many refs one push may move is one answer for both ways a push can arrive, and the bundle
/// is held to it twice: where it stops being bytes - so a count the sender chose never becomes an
/// allocation here - and where every push is committed, which is the one place all four commands
/// reach.
#[test]
fn a_bundle_is_as_many_refs_as_a_push_may_carry_and_no_more() {
    let mut bundle = PushBundle {
        records: Vec::new(),
        refs: Vec::new(),
    };
    for _ in 0..=MAX_REF_UPDATES {
        bundle.refs.push(RefCommand {
            branch: "main".to_owned(),
            expected: CommitHash::ZERO,
            new: CommitHash::ZERO,
            force: false,
        });
    }
    let error = decode_bundle(&encode_bundle(&bundle))
        .expect_err("a bundle carrying more refs than a push may was decoded");
    assert!(
        format!("{error:#}").contains(&MAX_REF_UPDATES.to_string()),
        "the bundle was refused for another reason: {error:#}"
    );

    // The same count on the path the transports build: a push is committed in one place, and a
    // count neither framing refused is refused there, before any of it is published.
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let token = bundle.refs.remove(0);
    let updates = bundle
        .refs
        .iter()
        .chain(std::iter::once(&token))
        .map(|command| {
            (
                format!("refs/heads/{}", command.branch),
                None,
                command.new,
                command.force,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(updates.len(), MAX_REF_UPDATES + 1);
    let push = Push::new(
        None,
        updates,
        "test push",
        PushPolicy::new(Vec::new(), true),
    );
    let error = push
        .commit(&repo)
        .expect_err("a push with more refs than one push may was committed");
    assert!(
        format!("{error:#}").contains(&MAX_REF_UPDATES.to_string()),
        "the push was refused for another reason: {error:#}"
    );
}

/// The area a live session stages into is not reaped: the deadline is about
/// being unaddressed, not about existing. A record write is what addresses a session
/// ([`PushSessions::stage`]), so it is the request that keeps the area - and it is also
/// where the record lands, in the same step.
#[test]
fn a_session_that_is_still_addressed_keeps_its_area() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let sessions = PushSessions::with_idle(Duration::from_millis(50));

    let name = sessions.open(&repo).unwrap();
    let area = repo.incoming_path(&name).unwrap();
    let relative = "symbols/aa/bb/cc";
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(20));
        sessions.stage(&repo, &name, relative, b"symbol").unwrap();
        assert!(
            area.join(relative).is_file(),
            "the area of a session that is being addressed was reaped"
        );
    }
    assert_eq!(sessions.lock().len(), 1);
}

/// Two uploads never share a staging area, and the server is what keeps them apart: every
/// session is opened by [`PushSessions::open`], its area is named and leased there, and a
/// request can only address a name it was answered. A name a client sent would make the two
/// one session - one area holding both their records, one `PUT refs` publishing what the
/// other upload was still writing - which is what the rule "the area is the session's, not
/// the client's" forbids.
#[test]
fn two_uploads_do_not_share_a_staging_area() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let sessions = PushSessions::with_idle(Duration::from_secs(3600));

    let first = sessions.open(&repo).unwrap();
    let second = sessions.open(&repo).unwrap();
    assert_ne!(
        first, second,
        "two uploads were given one name, so one area"
    );
    assert_ne!(
        repo.incoming_path(&first).unwrap(),
        repo.incoming_path(&second).unwrap(),
        "two uploads stage into one directory"
    );
    assert_eq!(sessions.lock().len(), 2);

    // A name this server never answered is not a session, and it is not opened here: a
    // request cannot bring in the name of the area it stages into.
    let error = sessions
        .stage(&repo, "session-1", "symbols/aa/bb/cc", b"symbol")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("no push session"),
        "{error:#}"
    );
    assert!(
        sessions.take(&repo, "session-1").is_err(),
        "a name this server never answered was taken as a session"
    );
    assert_eq!(sessions.lock().len(), 2);
}

/// A record write outside a push session is refused with one rule and each transport's own
/// way of opening a session: a client of stdio is told to send `PUSH`, not to add a query
/// parameter its transport has nowhere to put - a client that did what the other transport's
/// sentence said would never succeed.
#[test]
fn a_record_write_outside_a_session_names_how_this_transport_opens_one() {
    let temp = TempDir::new().unwrap();
    Repository::init(temp.path()).unwrap();

    let answer = stdio_session(
        temp.path(),
        StdioIdentity::Client,
        "PUT objects/aa/bb/cc 6\nsymbol\n",
    );
    assert!(
        answer.contains(crate::routes::RECORD_WRITES_NEED_A_SESSION),
        "the write was not refused with the shared rule: {answer:?}"
    );
    assert!(
        answer.contains("PUSH"),
        "the answer does not say how a stdio client opens a session: {answer:?}"
    );
    assert!(
        !answer.contains("?push="),
        "the answer names a request this transport does not have: {answer:?}"
    );
}

/// A record this server cannot read is this server's failure, and both transports say so: the
/// name has already been checked, so what is left is a loose file or a pack's index this binary
/// cannot read - `500` over HTTP, one `ERR` line over stdio. Only a name that is not a record
/// path is the request's own answer (`400`), and neither answer ends a stdio session.
#[test]
fn a_record_this_server_cannot_read_is_its_own_failure() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("app")).unwrap();
    // A directory where a loose record belongs: opening it succeeds on Unix and the read does
    // not, so this is a read failure and not a missing record, on every platform.
    fs::create_dir_all(repo.dir().join("objects/dd/ee/ff")).unwrap();

    // The route: the read failure is an error (HTTP's `500`, stdio's `ERR`), the name that is
    // not a record path is a refusal (`400`).
    let repositories = Repositories::new(
        root.path().to_path_buf(),
        Arc::new(PushSessions::with_idle(Duration::from_secs(60))),
        Arc::from([String::from("main")]),
    );
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let ask = |path: &'static str| Ask {
        method: "GET",
        path,
        body: &[],
        admin: true,
        answers: &room,
    };
    assert!(
        answer(&repositories, &ask("/app/files/objects/dd/ee/ff")).is_err(),
        "a record this server cannot read was answered as the request's mistake"
    );
    let refused = answer(&repositories, &ask("/app/files/etc/passwd")).unwrap();
    assert!(
        matches!(&refused, Answer::Refused(text) if text == crate::answers::INVALID_RECORD_NAME),
        "a name that is not a record path was not refused as one"
    );

    // The session: both failures are answered, and the next command is still served.
    let answered = stdio_session(
        &root.path().join("app"),
        StdioIdentity::Admin,
        "GET objects/dd/ee/ff\nGET etc/passwd\nSOURCE\n",
    );
    let lines: Vec<&str> = answered.lines().collect();
    assert_eq!(lines.len(), 3, "{answered:?}");
    assert!(
        lines[0].starts_with("ERR "),
        "a record this server cannot read had no answer: {answered:?}"
    );
    assert_eq!(
        lines[1],
        format!("ERR {}", crate::answers::INVALID_RECORD_NAME),
        "a name that is not a record path was answered as something else: {answered:?}"
    );
    assert_eq!(
        lines[2], "OK 0",
        "the session stopped serving after a failed read: {answered:?}"
    );
}

/// A record the staging area will not take is this server's failure and not the request's -
/// `500` over HTTP, an `ERR` line over stdio - while only the request's own names are refused
/// as its mistake: a session this server never answered, and a bundle record that is not one a
/// bundle may carry. Both routes that stage records end in that one answer
/// (`staging_answer`), so the split is pinned here by the type of the failure.
#[test]
fn a_staging_area_this_server_cannot_write_is_its_own_failure() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("app")).unwrap();
    let sessions = Arc::new(PushSessions::with_idle(Duration::from_secs(60)));
    let repositories = Repositories::new(
        root.path().to_path_buf(),
        Arc::clone(&sessions),
        Arc::from([String::from("main")]),
    );
    let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    let area = sessions.open(&repo).unwrap();

    // A directory where the record belongs: `staged_size` succeeds and the write's rename onto
    // it does not, which is what a full disk, a `tmp` this process may not write or a mount
    // that went read-only looks like from `PushSession::stage`.
    let relative = "objects/aa/bb/cc";
    fs::create_dir_all(repo.incoming_path(&area).unwrap().join(relative)).unwrap();
    let path = format!("/app/files/{relative}?push={area}");
    let failed = answer(
        &repositories,
        &Ask {
            method: "PUT",
            path: &path,
            body: b"record",
            admin: true,
            answers: &room,
        },
    );
    assert!(
        failed.is_err(),
        "a record this server could not stage was answered as the request's mistake"
    );

    // A session name this server never answered is the request's own answer, on the same
    // route and through the same decision.
    let refused = answer(
        &repositories,
        &Ask {
            method: "PUT",
            path: "/app/files/objects/aa/bb/cc?push=made-up",
            body: b"record",
            admin: true,
            answers: &room,
        },
    )
    .unwrap();
    assert!(
        matches!(&refused, Answer::Refused(text) if text.contains("no push session")),
        "a session the server never opened was not refused as the request's mistake"
    );

    // A bundle record that is not one a bundle may carry - a zero hash - is the request's
    // answer too; the area that takes a record it can write is not.
    let bundle = encode_bundle(&PushBundle {
        records: vec![arche_core::pack::PackRecord {
            kind: arche_core::pack::PackKind::Symbol,
            hash: arche_core::Hash32::ZERO,
            payload: b"symbol".to_vec(),
        }],
        refs: Vec::new(),
    });
    let refused = answer(
        &repositories,
        &Ask {
            method: "POST",
            path: "/app/push",
            body: &bundle,
            admin: true,
            answers: &room,
        },
    )
    .unwrap();
    assert!(
        matches!(&refused, Answer::Refused(text) if text.contains("zero hash")),
        "a bundle record that is not one was not refused as the request's mistake"
    );
}

/// The comment store is read and merged in the command that asks for it, so a store this server
/// cannot read is that command's answer - one `ERR` line naming the reason, the way HTTP's `500`
/// carries it - and not the end of the session with no frame at all.
#[test]
fn a_stdio_session_answers_a_comment_store_it_cannot_read() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("app")).unwrap();
    repo.create_technical_system("app").unwrap();
    // A store this build cannot decode: what a truncated or newer `.arche/comments` looks like.
    fs::write(repo.dir().join("comments"), b"XXXX").unwrap();

    // A table this build cannot read either, declared the way the client declares it: the
    // length frames the rest of the stream, so the merge is the command's answer.
    let incoming = b"CMT1\x09\x00\x00\x00\x00";
    let mut script = format!("COMMENTS\nCOMMENTS {}\n", incoming.len()).into_bytes();
    script.extend_from_slice(incoming);
    script.extend_from_slice(b"SOURCE\n");

    let answered = stdio_session_bytes(&root.path().join("app"), StdioIdentity::Admin, &script);
    let answered = String::from_utf8(answered).unwrap();
    let lines: Vec<&str> = answered.lines().collect();
    assert_eq!(lines.len(), 3, "{answered:?}");
    for (index, line) in lines.iter().take(2).enumerate() {
        assert!(
            line.starts_with("ERR "),
            "the store a command asked about had no answer ({index}): {answered:?}"
        );
    }
    assert_eq!(
        lines[2], "OK 0",
        "the session stopped serving after a store it could not read: {answered:?}"
    );
}

/// A stdio session is judged by the branch rule too: Foundry's agents push over SSH,
/// and that is the transport the server used to leave unjudged, so a client that
/// presents no admin identity must not be able to move `main` - while a session the
/// process started as the admin moves the same refs, exactly like a request carrying
/// the admin token.
#[test]
fn a_stdio_session_is_judged_by_the_same_branch_rule() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    // A commit on another branch, so the ref update below moves `main` onto a commit
    // the repository can serve: what refuses it is then the branch rule and nothing
    // else.
    repo.branch_create("feature").unwrap();
    repo.checkout("feature", false).unwrap();
    repo.create_technical_system("second").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("second", true).unwrap();
    let tip = repo.ref_hash("refs/heads/feature").unwrap().unwrap();
    // The value the client last saw `main` at: the expectation a push carries.
    let base = repo.ref_hash("refs/heads/main").unwrap().unwrap();
    let refset = format!(
        "REFSET\nmain\t{}\t{}\t1\nEND\n",
        base.to_hex(),
        tip.to_hex()
    );

    let client = stdio_session(temp.path(), StdioIdentity::Client, &refset);
    assert!(
        client.contains("ERR protected branch main may only be moved by the admin"),
        "a client moved a protected branch over stdio: {client:?}"
    );

    let admin = stdio_session(temp.path(), StdioIdentity::Admin, &refset);
    assert_eq!(admin, "OK\n", "the admin was refused: {admin:?}");
    assert_eq!(
        repo.ref_hash("refs/heads/main").unwrap(),
        Some(tip),
        "the admin's push did not move the branch"
    );
}

/// One stdio session over a script, and the answer it wrote.
fn stdio_session(root: &Path, identity: StdioIdentity, commands: &str) -> String {
    String::from_utf8(stdio_session_bytes(root, identity, commands.as_bytes())).unwrap()
}

/// The same session over a script of bytes, for a command that carries a store rather than text.
fn stdio_session_bytes(root: &Path, identity: StdioIdentity, commands: &[u8]) -> Vec<u8> {
    let options = ServerOptions::new(root);
    let mut input = BufReader::new(commands);
    let mut output = Vec::new();
    run_stdio(&options, identity, &mut input, &mut output).unwrap();
    output
}

/// The table a `COMMENTS` answer carried, and the length its `OK` line declared.
fn a_comment_store_answer(answer: &[u8]) -> (&[u8], usize) {
    let end = answer
        .iter()
        .position(|byte| *byte == b'\n')
        .expect("the answer has no length line");
    let head = std::str::from_utf8(&answer[..end]).expect("the length line is not text");
    let declared = head
        .strip_prefix("OK ")
        .unwrap_or_else(|| panic!("the answer is not an OK line: {head:?}"))
        .parse::<usize>()
        .expect("the length line is not a number");
    (&answer[end + 1..], declared)
}

/// The branch rule is a policy that has to be readable back, and one that cannot be
/// mistyped into silence: a protected value that is not a branch name matches no
/// branch and would protect nothing, so it is refused when the server starts instead
/// of being carried along. What did take effect is what the startup line names -
/// including the empty set (only a library caller can ask for it), which is a policy
/// too and is named as such rather than looking like a default.
#[test]
fn a_protected_branch_rule_is_validated_and_named() {
    let default = ServerOptions::new("root");
    default.validate().unwrap();
    assert_eq!(default.protected_line(), "main");

    let misspelt = ServerOptions::new("root").protected(vec!["release branch".to_owned()]);
    let error = format!("{:#}", misspelt.validate().unwrap_err());
    assert!(
        error.contains("invalid protected branch name"),
        "a name that can never match a branch was accepted: {error}"
    );

    // `--protect release` protects `release` and no longer `main`: the set is the
    // flags', not the flags plus the default, and this is the value the server says.
    let replaced = ServerOptions::new("root").protected(vec!["release".to_owned()]);
    assert_eq!(replaced.protected_line(), "release");

    let nothing = ServerOptions::new("root").protected(Vec::new());
    nothing.validate().unwrap();
    assert_eq!(nothing.protected_line(), "none");
}

/// A zero timeout is not "no limit", it is a server that fails every request: the socket
/// refuses a zero wait (`set_read_timeout` / `set_write_timeout` answer `InvalidInput`, so
/// the head is never read and even the `400` cannot be written), and a request given no
/// time at all runs out before its first byte is read. Neither value can take effect, so
/// both are refused where the protected names are refused - when the server starts, with
/// an error naming the option, instead of on every request with one blaming the request.
#[test]
fn a_timeout_that_cannot_take_effect_is_refused() {
    ServerOptions::new("root").validate().unwrap();

    let no_io_wait = ServerOptions::new("root").io_timeout(Duration::ZERO);
    let error = format!("{:#}", no_io_wait.validate().unwrap_err());
    assert!(
        error.contains("io_timeout"),
        "a zero wait on a read or a write was accepted: {error}"
    );

    let no_request_time = ServerOptions::new("root").request_timeout(Duration::ZERO);
    let error = format!("{:#}", no_request_time.validate().unwrap_err());
    assert!(
        error.contains("request_timeout"),
        "a request given no time at all was accepted: {error}"
    );

    // The startup path asks the same question, so the refusal happens before the listening
    // line is printed and before the first `accept`: a server that cannot serve a single
    // request is not one that starts and then blames each request for it.
    let temp = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let error = format!(
        "{:#}",
        crate::http::serve_with_listener(
            &ServerOptions::new(temp.path()).io_timeout(Duration::ZERO),
            listener,
        )
        .unwrap_err()
    );
    assert!(
        error.contains("io_timeout"),
        "a server with a zero io_timeout started anyway: {error}"
    );
}

/// A connection limit of zero is the same kind of value as a zero timeout: it is not a
/// policy ("no limit", which some configuration conventions read `0` as) but a server that
/// serves nothing. `Connections::enter` refuses every connection at `0`, so the server
/// would print its listening line, accept, and answer every peer `503 too many
/// connections` - a text that blames the server's load and not the value that was set.
/// It is refused where it is configured, naming the option, before the loop starts.
#[test]
fn a_connection_limit_that_serves_nothing_is_refused() {
    let no_connections = ServerOptions::new("root").max_connections(0);
    let error = format!("{:#}", no_connections.validate().unwrap_err());
    assert!(
        error.contains("max_connections"),
        "a limit of zero connections was accepted: {error}"
    );

    // One is the smallest limit that serves something, and it stays accepted.
    ServerOptions::new("root")
        .max_connections(1)
        .validate()
        .unwrap();

    let temp = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let error = format!(
        "{:#}",
        crate::http::serve_with_listener(
            &ServerOptions::new(temp.path()).max_connections(0),
            listener,
        )
        .unwrap_err()
    );
    assert!(
        error.contains("max_connections"),
        "a server with a connection limit of zero started anyway: {error}"
    );
}

/// An answer is bounded by the time of the request it answers, like the request itself:
/// a peer that reads a byte inside every write window never trips the per-write timeout,
/// so without that bound a `GET` of one large record would take as long as the peer chose
/// to take over it - one thread, one connection slot and the bytes the answer is being
/// written out of, for as long as it liked. What ends such an answer is its own deadline,
/// and the line the server logs names the answer nobody read instead of leaving the slot
/// looking like one that leaked.
#[test]
fn an_answer_is_given_up_when_the_peer_does_not_read_it() {
    // Larger than the socket buffers, so writing it has to wait on the peer past them.
    const BODY: usize = 32 * 1024 * 1024;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // One write may wait far longer than the answer may take, so what ends the answer is
    // its deadline and not a stalled write.
    let deadline = Deadline::new(Duration::from_secs(60), Duration::from_millis(300));
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        write_response(&mut stream, deadline, "200 OK", &vec![0u8; BODY])
    });

    // The peer connects and reads nothing at all.
    let peer = TcpStream::connect(address).unwrap();
    let started = Instant::now();
    let written = server.join().unwrap();
    let waited = started.elapsed();

    let error = format!("{:#}", written.unwrap_err());
    assert!(
        error.contains("the answer was not read within"),
        "the answer was given up without saying why: {error}"
    );
    assert!(
        waited < Duration::from_secs(10),
        "the answer waited {waited:?} on a peer that read none of it"
    );
    drop(peer);
}
