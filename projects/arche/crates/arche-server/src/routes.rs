//! The routes of a server: what a request asks for, decided once for every transport.
//!
//! A transport is an encoding ([`crate`]): a request becomes an [`Ask`], and an [`Answer`]
//! becomes the bytes that transport sends. Everything between the two is decided here -
//! which repository a path names, what a push publishes, what a listing names, and which
//! of the ways it can end is the request's mistake, this server's failure, or a state that
//! ends by itself - so that a rule cannot be written twice, once per transport, and read as
//! two different answers.
//!
//! An answer is a value ([`Answer`]) and not a status line, because a status line is HTTP's:
//! the same answer is `413 Content Too Large` over HTTP and one `ERR` line over stdio, and
//! the sentence a client reads belongs to neither of them. The one place a transport shows
//! through a sentence is how a client asks for what it lacks: what a record write outside a
//! session is refused with is one sentence ([`RECORD_WRITES_NEED_A_SESSION`]), and how a
//! client of that transport opens a session is said in that transport's own words
//! ([`HTTP_SESSION_QUERY`] over HTTP, `PUSH` over stdio). What a route cannot do at all is
//! an error: it means this server failed, which is `500` over HTTP and the same `ERR` line
//! over stdio.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use arche_core::pack::decode_bundle;
use arche_core::protocol::{decode_query_value, valid_record_path, validate_repository_name};
use arche_core::{AlreadyExists, NoSuchRepository, Repository, is_unfinished_initialisation};

use crate::answers::{
    CommentsAnswer, INVALID_RECORD_NAME, ListingAnswer, ListingRequest, RecordAnswer, RefListing,
    answer_room_message, comments_answer, comments_import, listing_answer, listing_query,
    listing_too_large_message, query_pairs, query_value, record_answer, ref_listing_answer,
    too_large_message,
};
use crate::body::{AnswerBody, Body, HeldBytes, MAX_ANSWER_BODY, text};
use crate::push::{
    InvalidBundleRecord, ProtectedBranch, Push, PushPolicy, RefUpdates, push_updates, stage_bundle,
};
use crate::session::{
    InvalidSessionName, NoSuchSession, PushSession, PushSessions, SessionFull, SessionGivenUp,
    TooManySessions,
};

/// What a record write outside a push session is refused with.
///
/// The rule is one, so the sentence is one: a record written on its own is made reachable
/// by a later, separate refs request, and no guard covers the window between the two - which
/// is why records arrive in a session the server opened.
///
/// What that sentence does *not* say is how a client of a transport opens one, because the
/// two do it differently and neither syntax is the rule: HTTP takes the session as the query
/// parameter of the write ([`HTTP_SESSION_QUERY`]), stdio opens one with a `PUSH` line
/// ([`crate::stdio`]). A client reads this answer to tell "send it in a session" from "this
/// write is wrong", so the shared part says what the request lacks and each transport adds
/// the way it asks for a session in its own words - a sentence naming one transport's
/// syntax is a sentence the other transport's client cannot act on.
pub(crate) const RECORD_WRITES_NEED_A_SESSION: &str = "record writes require a push session";

/// How a client of this transport names the session it writes a record into.
///
/// It is the parameter [`write_record`] reads the session name out of
/// ([`crate::session::PushSessions::open`] is what answers it), so a refusal a client of
/// this transport reads names a request it can actually make.
const HTTP_SESSION_QUERY: &str = "?push=<session>";

/// The repositories one server serves, and what a route answers from.
///
/// The root and the branches only an admin may move are the policy; the session registry is
/// the state the requests share. They are one value because they belong to one server: a
/// second registry would be a second limit that limits nothing the first one does.
pub(crate) struct Repositories {
    root: PathBuf,
    sessions: Arc<PushSessions>,
    protected: Arc<[String]>,
}

impl Repositories {
    pub(crate) fn new(
        root: PathBuf,
        sessions: Arc<PushSessions>,
        protected: Arc<[String]>,
    ) -> Self {
        Self {
            root,
            sessions,
            protected,
        }
    }

    /// The directory the repositories are stored under.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// The branch rule a push carried by this request is judged by.
    ///
    /// The identity is the request's own - the token it carried, or the process that
    /// started a stdio session - and the rule is the same value either way
    /// ([`PushPolicy`]), so the two transports cannot judge the same refs differently.
    fn policy(&self, admin: bool) -> PushPolicy {
        PushPolicy::new(Arc::clone(&self.protected), admin)
    }
}

/// One request, as a route reads it: what it asks for, what it carries, and who it is.
pub(crate) struct Ask<'a> {
    pub(crate) method: &'a str,
    /// The path of the request, query included and not yet decoded.
    pub(crate) path: &'a str,
    pub(crate) body: &'a [u8],
    /// Whether this identity may move a protected branch.
    pub(crate) admin: bool,
    /// The room the process has for the answer being built, which is what a route that answers
    /// with a repository's own size - a record that is a pack, a ref listing, the repositories
    /// this server holds - reads against ([`crate::body::MAX_IN_FLIGHT_ANSWERS`]).
    pub(crate) answers: &'a Arc<HeldBytes>,
}

/// The answer to a request, before a transport frames it.
///
/// It is not a value to copy or compare: a body carries the room it holds of the process until
/// it has been written ([`AnswerBody`]), and that is one lifetime, not a shape.
pub(crate) enum Answer {
    /// `200 OK`: this body is the answer.
    Body(AnswerBody),
    /// `201 Created`: the repository was made, and there is nothing else to say.
    Made,
    /// `400 Bad Request`: the request itself is wrong, and this says what is wrong with it.
    Refused(String),
    /// `403 Forbidden`: this identity may not move that branch.
    Forbidden(String),
    /// `404 Not Found`: no such name. What a transport says about it is its own - stdio
    /// names the record it could not read.
    Missing,
    /// `404 Not Found`: there is no repository under this name - the directory is not there,
    /// or it holds an initialisation that never finished - and this says which of the two.
    /// The name is the request's, so the answer is: a client reading `500` for a remote it
    /// spelled wrong would take a configured name for a broken server ([`NoSuchRepository`]).
    MissingRepository(String),
    /// `404 Not Found`: the branch the listing was asked about is not one this repository
    /// has. The body is [`arche_core::protocol::BRANCH_NOT_FOUND`], so a client can tell it
    /// apart from a server that does not know `?branch=` at all.
    MissingBranch,
    /// `405 Method Not Allowed`: the route has no answer for that method.
    NotAllowed,
    /// `409 Conflict`: the name is taken, or the upload can only be started again.
    Conflict(String),
    /// `413 Content Too Large`: more than one answer may carry.
    TooLarge(String),
    /// `503 Service Unavailable`: this server is busy with normal work, and the same
    /// request can be sent again unchanged.
    Busy(String),
}

/// Answer one request.
///
/// The first segment of the path names the repository directory under the root. It is
/// decoded here, by the same rule the `?name=` of `POST /repos` is read with, so that a name
/// is addressed as the name it is: a space, a `?`, a `#` or a character outside ASCII is
/// `%20`, `%3F`, `%23` or its UTF-8 bytes in a path, and a segment read as it stands would
/// name a repository whose name is that text - or, for a `?`, only the part of it before the
/// query. A segment that is not valid percent-encoding names no repository this server has,
/// and reading it as some other name would open the wrong one.
pub(crate) fn answer(repositories: &Repositories, ask: &Ask<'_>) -> Result<Answer> {
    let path = ask.path.split('?').next().unwrap_or(ask.path);
    let path = path.trim_start_matches('/');
    let (segment, rest) = path.split_once('/').unwrap_or((path, ""));
    let Some(repo) = decode_query_value(segment) else {
        return Ok(Answer::Refused(format!(
            "repository name {segment:?} in the request path is not correctly encoded"
        )));
    };
    let repo = repo.as_str();
    // A name this server would not create is not one it addresses either, and a request
    // that tries is refused before it becomes a path. The refusal is the request's, not this
    // server's: `POST /repos` answers the same name with `400`, and a client reads a `500`
    // as "the server is broken" rather than as "this name is not one a repository can have"
    // - a remote configured with such a name would look like a failing server.
    if let Err(error) = validate_repository_name(repo) {
        return Ok(Answer::Refused(format!("{error:#}")));
    }
    match (ask.method, repo, rest) {
        ("GET", "repos", "") => list_repositories(repositories, ask.answers),
        ("POST", "repos", "") => create_repository(repositories, ask),
        _ => {
            // There is no repository under this name - a directory that is not there at all, or
            // an initialisation a killed `arche init` / `arche clone` left unfinished - which is
            // the request's own answer and not this server's failure: a client whose remote is
            // misspelt reads `404` and looks at the name (the same judgement the name check
            // above makes), while a `.arche` that is there and cannot be read stays an error
            // ([`NoSuchRepository`], [`Answer::MissingRepository`]).
            let repository = match Repository::open(repositories.root.join(repo)) {
                Ok(repository) => repository,
                Err(error) if error.downcast_ref::<NoSuchRepository>().is_some() => {
                    return Ok(Answer::MissingRepository(format!("{error:#}")));
                }
                Err(error) => return Err(error),
            };
            about_a_repository(repositories, &repository, ask, rest)
        }
    }
}

/// The answer that is a comment store, as one transport answers it.
///
/// The rule is [`crate::answers::comments_answer`]'s - a table that belongs to the store, held
/// against the room the process has for answers and bounded by what one answer may carry - and
/// this is only that answer in the words of this transport's [`Answer`]: a table past the bound
/// is `413`, one the process has no room for is `503`, and both can be sent again.
fn comment_store_answer(bytes: Vec<u8>, answers: &Arc<HeldBytes>) -> Answer {
    comment_answer_of(comments_answer(bytes, answers))
}

/// One [`CommentsAnswer`] in the words of this transport's [`Answer`]: the table is the body,
/// `413` for one past the bound a single answer may carry, `503` for one the process has no room
/// for. Whether the request wrote anything before that answer is the rule's
/// ([`crate::answers::comments_import`]): the `503`, and the `413` of a store that was already
/// past the bound, are asked before a store is written; the one `413` that follows a write is
/// the merge that carried the store past the bound.
fn comment_answer_of(answer: CommentsAnswer) -> Answer {
    match answer {
        CommentsAnswer::Body(body) => Answer::Body(body),
        CommentsAnswer::TooLarge => Answer::TooLarge(too_large_message()),
        CommentsAnswer::Busy => Answer::Busy(answer_room_message()),
    }
}

/// `GET /repos`: the repositories this server offers, one name per line.
///
/// How many there are is the root's, not the request's, so the answer is built against the room
/// the process has for answers and bounded by what one answer may carry - the same rule a ref
/// listing and a record are answered under ([`crate::answers`]). The names are held twice while
/// the answer is made - once as the sorted list, because one name per line has to be in order,
/// and once as the lines - and both copies are under the same bound.
fn list_repositories(repositories: &Repositories, answers: &Arc<HeldBytes>) -> Result<Answer> {
    let mut names = Vec::new();
    let mut listed = 0usize;
    for entry in fs::read_dir(repositories.root())? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.path().join(".arche").is_dir() {
            continue;
        }
        // The answer is one name per line, so a directory name that is not one name - a
        // line break in it is two repositories, a name that is not a path segment is none -
        // is left out instead of breaking the list for every other name in it. Creation
        // refuses such a name; what an older version left behind is what this covers.
        //
        // What the listing offers has to be what a request for it can read. A directory
        // holding an initialisation that never finished is one every request for it answers
        // with the error `Repository::open` gives - the lease says a killed `arche init` or
        // `arche clone` left it - so it is not a repository a client may clone from or push
        // to, and naming it here would offer a repository that cannot be used. The next
        // `arche init` there fills it, and it is listed from then on.
        //
        // The name has to be one a request can spell as well: the first segment of a request
        // path is decoded to UTF-8 (`decode_query_value`), so a directory whose name is not
        // UTF-8 is one no request addresses, and replacing its bytes with U+FFFD
        // (`to_string_lossy`) would list a name that opens nothing - the request for it
        // reaches `Repository::open` with a directory that is not there and answers `404`.
        // Such a name is left out, like a name that is not one path segment.
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let name = name.to_owned();
        if validate_repository_name(&name).is_ok() && !is_unfinished_initialisation(&entry.path()) {
            if listed + name.len() + 1 > MAX_ANSWER_BODY {
                return Ok(Answer::TooLarge(too_large_message()));
            }
            listed += name.len() + 1;
            names.push(name);
        }
    }
    names.sort();
    let mut held = answers.watch();
    let mut body = String::new();
    for (index, name) in names.into_iter().enumerate() {
        if !held.count(name.len() + 1) {
            return Ok(Answer::Busy(answer_room_message()));
        }
        if index > 0 {
            body.push('\n');
        }
        body.push_str(&name);
    }
    Ok(Answer::Body(AnswerBody::held(body.into_bytes(), held)))
}

/// `PUT /<repo>/comments`: merge the request's table into this repository's, and answer
/// with the merged one.
///
/// The rule is [`crate::answers::comments_import`]'s, and it is the one stdio's `COMMENTS
/// <len>` command takes as well: the answer is the merged table, so a store already past the
/// bound and a request the process has no room for are refused before the store is written -
/// that `413`, and the `503`, are requests that wrote nothing and may be sent again (design.md
/// §14.3). The exception is the merge that carries the store past the bound itself: those bytes
/// are written and then refused `413`, because the one merge `arche-core` offers writes as it
/// merges ([`crate::answers::comments_import_with`]), and the table it wrote is refused to every
/// later request as well - sending that request again changes nothing. The sentence of each
/// refusal is stated with the rule.
fn comment_import(repo: &Repository, ask: &Ask<'_>) -> Result<Answer> {
    Ok(comment_answer_of(comments_import(
        repo,
        ask.body,
        ask.answers,
    )?))
}

/// `POST /repos:name=&source=`: make a repository, or say why it cannot be made.
fn create_repository(repositories: &Repositories, ask: &Ask<'_>) -> Result<Answer> {
    let query = ask.path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut name = None;
    let mut source = None;
    // The query is read through the crate's one parser (`query_pairs`, `query_value`), the
    // same one a listing and the `?push=` of a record write are read with: one rule for how a
    // pair is split, and one sentence for a value that is not valid percent-encoding.
    for (key, value) in query_pairs(query) {
        // Both are the client's text, and a source URL holds `://` and often `?` and `&`:
        // the value is decoded here, so the repository is created with what the client
        // meant and not with what a URL escaping layer turned it into.
        let value = match query_value(key, value) {
            Ok(value) => value,
            Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
        };
        match key {
            "name" => name = Some(value),
            "source" => source = Some(value),
            _ => {}
        }
    }
    let Some(name) = name else {
        return Ok(Answer::Refused("missing name".to_owned()));
    };
    // The name is a directory under the root and a line of the listing [`list_repositories`]
    // answers, and it comes from a query parameter: empty or `.` names the serve root
    // itself, `/` or `..` leaves it, and a line break is two repositories in a list that
    // holds one per line. It is refused here, where it would become a path.
    if let Err(error) = validate_repository_name(&name) {
        return Ok(Answer::Refused(format!("{error:#}")));
    }
    // A name that is already taken - by a repository, by a claim another initialisation is
    // filling right now, or by a `.arche` that is not a directory - is the request's own
    // answer, not this server's failure; [`created_answer`] says which of the two a failure
    // is by its type, not by its text.
    match Repository::init_with_source(repositories.root.join(&name), source.as_deref()) {
        Ok(_) => Ok(Answer::Made),
        Err(error) => created_answer(error),
    }
}

/// The answer to a request about one repository of this server.
fn about_a_repository(
    repositories: &Repositories,
    repo: &Repository,
    ask: &Ask<'_>,
    rest: &str,
) -> Result<Answer> {
    match (ask.method, rest) {
        // The three read paths below are one implementation each, and the same ones the
        // stdio commands run: what a transport adds is the encoding of the answer, never the
        // rule that produced it.
        ("GET", "refs") => Ok(match ref_listing_answer(repo, ask.answers)? {
            RefListing::Body(body) => Answer::Body(body),
            RefListing::TooLarge => Answer::TooLarge(too_large_message()),
            RefListing::Busy => Answer::Busy(answer_room_message()),
        }),
        ("GET", "source") => Ok(Answer::Body(AnswerBody::bounded(
            repo.source_url().unwrap_or_default().as_bytes().to_vec(),
        ))),
        ("PUT", "refs") => ref_push(repositories, repo, ask),
        ("POST", "push-session") => open_session(repositories, repo),
        ("POST", "push") => bundle_push(repositories, repo, ask),
        ("GET", "comments") => Ok(comment_store_answer(repo.export_comments()?, ask.answers)),
        ("PUT", "comments") => comment_import(repo, ask),
        ("GET", "files") => listing(repo, ask.path),
        (method, relative) => match Body::record_write(relative) {
            None => Ok(Answer::Missing),
            // The same split `Body::of` bounds the request with, so the route and the bound
            // cannot read one path as two different requests.
            Some(relative) => match method {
                // A listing names the path a record is stored under, and a repack moves
                // loose records into a pack and removes them - which is what happens after
                // every push. `record_bytes` serves a packed record through that same path;
                // reading the loose file alone answers 500 for every record the branch
                // listing just named.
                //
                // What is left after the answer variants is this server failing to read the
                // record the name addresses - a loose file it cannot open or read, a pack
                // index it cannot read - so it is an error here, which `http::handle` answers
                // `500` and stdio answers with the same `ERR` line: only a name that is not a
                // record path is the request's own answer (`RecordAnswer::InvalidName`).
                "GET" => Ok(match record_answer(repo, relative, ask.answers)? {
                    RecordAnswer::Body(body) => Answer::Body(body),
                    RecordAnswer::Missing => Answer::Missing,
                    // The read stopped at the piece that would have taken the answer past its
                    // bound, so what was read is given up here ([`RecordAnswer`]).
                    RecordAnswer::TooLarge => Answer::TooLarge(too_large_message()),
                    RecordAnswer::Busy => Answer::Busy(answer_room_message()),
                    RecordAnswer::InvalidName => Answer::Refused(INVALID_RECORD_NAME.to_owned()),
                }),
                // A record written on its own is made reachable by a later, separate refs
                // request, so no guard can cover the window between the two and a collection
                // pass would delete the record inside it. Records therefore only arrive in a
                // push session, which publishes them and moves the refs under one guard.
                "PUT" => write_record(repositories, repo, ask, relative),
                _ => Ok(Answer::NotAllowed),
            },
        },
    }
}

/// `PUT /<repo>/refs?push=`: publish what the session staged, and move the refs.
fn ref_push(repositories: &Repositories, repo: &Repository, ask: &Ask<'_>) -> Result<Answer> {
    // The session is taken out of the registry before anything is decided about the
    // request, so the area it staged into is given up whether this request publishes it or
    // refuses it. A refusal below drops the session with the same effect - and a name this
    // server did not open is refused here, before any of the refs are judged: the records it
    // staged are not in an area this server holds, so there would be nothing to publish.
    let session = match push_id(ask.path) {
        Ok(Some(name)) => match repositories.sessions.take(repo, &name) {
            Ok(session) => Some(session),
            Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
        },
        Ok(None) => None,
        // A `?push=` that is not valid percent-encoding is the request's own mistake, and
        // it is refused before any ref is judged: a push that went on would publish nothing
        // (there is no session whose area to publish) and move the refs anyway.
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    // The same line-by-line judgement the stdio block gets, from the same code
    // ([`RefUpdates`]): one push, whatever carries its refs.
    let body = match text(ask.body) {
        Ok(body) => body,
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    let mut refs = RefUpdates::default();
    for line in body.lines() {
        refs.line(line);
    }
    let updates = match refs.finish() {
        Ok(updates) => updates,
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    // Committing the push - judging the branch rule, publishing what the session staged and
    // moving the refs - is one implementation, shared with `POST /push` and with both stdio
    // commands that carry a push.
    push_answer(
        Push::new(
            session,
            updates,
            "HTTP ref push",
            repositories.policy(ask.admin),
        )
        .commit(repo),
    )
}

/// `POST /<repo>/push-session`: an area for a push that arrives one record at a time.
fn open_session(repositories: &Repositories, repo: &Repository) -> Result<Answer> {
    // The records of a push that arrives one at a time wait in a staging area until the refs
    // request publishes them, and that area belongs to one upload: two clients that stage
    // into one area publish each other's records, and one of them loses the records it is
    // still sending. A name a client picks cannot keep them apart, because nothing tells two
    // clients that picked the same name from one client sending twice - so the session is
    // opened here, its area is named and leased by the server, and this answer carries the
    // name every later request of that upload is addressed by.
    //
    // The name is the server's, so nothing this can fail on is the request's: the answer
    // says which of the two it was ([`session_answer`]), which is what lets a client tell
    // "busy" from "this server cannot stage anything right now".
    match repositories.sessions.open(repo) {
        Ok(name) => Ok(Answer::Body(AnswerBody::bounded(name.into_bytes()))),
        Err(error) => session_answer(error),
    }
}

/// `POST /<repo>/push`: one push that carries its records in its body.
fn bundle_push(repositories: &Repositories, repo: &Repository, ask: &Ask<'_>) -> Result<Answer> {
    let bundle = match decode_bundle(ask.body) {
        Ok(bundle) => bundle,
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    let updates = match push_updates(&bundle) {
        Ok(updates) => updates,
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    // The bundle lands in a session of its own, so a bundle that fails half-way - and
    // leaves the records it wrote behind - gives its area up instead of leaving it in
    // `incoming/`. That session is this request's own - it is staged into, published and
    // given up before the answer goes out - so it never enters the registry whose size the
    // table bounds ([`PushSessions`]): a full table is not a state this route can be
    // refused with, and the answer that says "busy, try again" belongs to
    // `POST /push-session` alone. What can fail here is making the area or its lease, which
    // is this server's failure and is answered `500` by the transport - the answer
    // [`session_answer`] gives that same failure.
    let session = PushSession::open(repo)?;
    // A record the bundle may not carry - a zero hash, an object payload too short to hold the
    // form its record is stored with - is the request's own answer (`400`), and an area this
    // server cannot write the records into is not: [`staging_answer`] tells the two apart by
    // the error's type, the way it does for a record that arrives on its own.
    if let Err(error) = stage_bundle(&session, &bundle) {
        return staging_answer(error);
    }
    push_answer(
        Push::new(
            Some(session),
            updates,
            "HTTP push",
            repositories.policy(ask.admin),
        )
        .commit(repo),
    )
}

/// `GET /<repo>/files?branch=&after=`: one page of a record listing, or the whole of it.
fn listing(repo: &Repository, path: &str) -> Result<Answer> {
    let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
    // Both values are the client's text: a branch name holds `&`, `=` and `#` as well as
    // `feat/x` does, so it is decoded before it is compared against the branches this
    // repository holds.
    let (branch, after) = match listing_query(query) {
        Ok(query) => query,
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    // `after=` is what a client that pages asks with, and an empty cursor is the first page:
    // the answer then says whether the listing goes on. A request without it is a client
    // that reads one listing, so it is answered with the whole listing - under the same
    // bound a page has, and refused when it does not fit one ([`listing_answer`]).
    let request = match after.as_deref() {
        Some(after) => ListingRequest::Page {
            after: (!after.is_empty()).then_some(after),
        },
        None => ListingRequest::Whole,
    };
    Ok(match listing_answer(repo, branch.as_deref(), request)? {
        // Over HTTP a page and a whole listing are the same bytes: the page carries its
        // marker line, and a client that does not page reads the names it got.
        ListingAnswer::Page(body) | ListingAnswer::Whole(body) => {
            Answer::Body(AnswerBody::bounded(body.into_bytes()))
        }
        // A branch the repository does not have is an answer - there is nothing of it to
        // list - and not the `500` a failed request gets.
        ListingAnswer::MissingBranch => Answer::MissingBranch,
        ListingAnswer::InvalidBranch(error) => Answer::Refused(error),
        ListingAnswer::TooLarge => Answer::TooLarge(listing_too_large_message()),
    })
}

/// `PUT /<repo>/files/<relative>?push=`: stage one record of an upload.
fn write_record(
    repositories: &Repositories,
    repo: &Repository,
    ask: &Ask<'_>,
    relative: &str,
) -> Result<Answer> {
    let name = match push_id(ask.path) {
        Ok(Some(name)) => name,
        // The shared sentence and this transport's way of opening a session: what a client
        // of HTTP can act on ([`HTTP_SESSION_QUERY`]).
        Ok(None) => {
            return Ok(Answer::Refused(format!(
                "{RECORD_WRITES_NEED_A_SESSION} ({HTTP_SESSION_QUERY})"
            )));
        }
        // The parameter is there and is not a name: telling the client it lacks a session
        // would send it to add the parameter it already carried, and the real mistake -
        // the encoding - would be missing from the answer.
        Err(error) => return Ok(Answer::Refused(format!("{error:#}"))),
    };
    if !valid_record_path(relative) {
        return Ok(Answer::Refused(INVALID_RECORD_NAME.to_owned()));
    }
    // The area is the session's, not the client's: the request names a session the server
    // opened (`POST /<repo>/push-session`) and answers no other, so two uploads cannot be put
    // in one directory - which would publish what one of them is still writing. The record
    // and that answer are one step, so a write cannot land in an area the upload has already
    // published or given up ([`PushSessions::stage`]).
    match repositories.sessions.stage(repo, &name, relative, ask.body) {
        Ok(()) => Ok(Answer::Body(AnswerBody::bounded(Vec::new()))),
        // Which of the four outcomes this write has - too large for one upload (`413`), an
        // upload that was given up (`409`), the request's own errors (`400`: a session name
        // this server never opened, or a record in the bundle that does not parse), or this
        // server failing to write the area (`Err`, which the transport answers `500`) - is
        // [`staging_answer`]'s, by the error's type.
        Err(error) => staging_answer(error),
    }
}

/// The `?push=` session name of a request, decoded.
///
/// It is the name the server answered when it opened the session ([`PushSessions::open`]),
/// carried back by the client, so reading it here is only ever comparing it with the names
/// the registry holds - it is never a path. The query is read with the crate's one parser
/// ([`query_pairs`], [`query_value`]); only the `push` pair is decoded.
///
/// `Ok(None)` is a request that carries no `push` parameter at all, and the error is a
/// `push` value that is not valid percent-encoding: those are two different requests, and
/// reading them as one made `PUT refs?push=%ZZ` a push with no session - the refs moved while
/// the records the client had uploaded were never published - while the same value on a
/// record write was answered "you need a session". A malformed request is `400`, the same
/// rule the repository name segment and `POST /repos`'s query are read under.
pub(crate) fn push_id(path: &str) -> Result<Option<String>> {
    let Some((_, query)) = path.split_once('?') else {
        return Ok(None);
    };
    let Some((_, value)) = query_pairs(query).find(|(key, _)| *key == "push") else {
        return Ok(None);
    };
    Ok(Some(query_value("push", value)?))
}

/// The answer to a request that asked for a push session.
///
/// Nothing an open can fail on belongs to the request: the client brings no name and no
/// content - the server names the session and leases the area ([`PushSessions::open`]) - so
/// `400`, which says "your request was wrong", is never the right answer here, and the two
/// failures are told apart by the error and not by its text.
///
/// A full table ([`TooManySessions`]) is a state of this process that ends by itself when an
/// upload is published or goes idle, so it is [`Answer::Busy`] - the same "busy, try again"
/// a peer with no connection slot gets - and a client that retries a moment later gets its
/// session. Only the registry answers it, so it is only `POST /push-session` that can be
/// answered it: `POST /push` stages a bundle in a session of its own, which is published and
/// given up within that request and never enters the table. Everything else is the server
/// failing to make the area (the staging directory or its lease cannot be written,
/// [`PushSession::open`]), which is an error here - the half `POST /push` shares, where
/// making the area of its bundle session fails the same way.
fn session_answer(error: anyhow::Error) -> Result<Answer> {
    if error.downcast_ref::<TooManySessions>().is_some() {
        return Ok(Answer::Busy(format!("{error:#}")));
    }
    Err(error)
}

/// The answer to a request that asked for a repository to be created.
///
/// `POST /repos` creates a directory under the root, and what it can fail on is two kinds of
/// thing. A name that is already taken is the request's own answer: a repository, a claim
/// another initialisation is filling right now, and a `.arche` that is not a directory are
/// one `AlreadyExists` ([`Repository::init_with_source`]), and [`Answer::Conflict`] says
/// exactly that - the client can tell "this name is taken, so the repository I meant is
/// there" from "the server is broken", which is what a `500` says. A creation retried after
/// a lost answer, a preparation step run twice, and two peers creating the same name at once
/// all land on this answer instead of on a `500` that leaves them no way to tell the two
/// apart.
///
/// Everything else is this server's failure: the root or the directory cannot be created,
/// the skeleton or the bootstrap commit cannot be written, and the claim cannot be asked
/// about at all. Which of the two it is decided by the error type, not by its text, like
/// [`session_answer`] and [`staging_answer`].
fn created_answer(error: anyhow::Error) -> Result<Answer> {
    if error.downcast_ref::<AlreadyExists>().is_some() {
        return Ok(Answer::Conflict(format!("{error:#}")));
    }
    Err(error)
}

/// The answer to a record a push session did not take.
///
/// The refusals are told apart by the error the session's own answer carries, not by its
/// text: an upload that would take more than one session may stage is
/// [`Answer::TooLarge`], one whose session has been given up - published, past its deadline,
/// or past what it may stage - is [`Answer::Conflict`], because the client can only start the
/// upload again, and a request that names a session this server never answered (or a name that
/// is not one of its session names) is the request's own mistake.
///
/// What is left is this server failing to put the record in the area - `staged_size`'s
/// `metadata`, `Repository::stage_incoming`'s write through `.arche/tmp` into the area: a disk
/// that is full, an area or a `tmp` this process may not write, a mount that went read-only -
/// and that is no more the request's mistake than a record this server cannot read is
/// ([`crate::routes`]'s `GET files/<record>`): it is an error here, which the transport
/// answers `500` over HTTP and with the same `ERR` line over stdio. Answering `400` for it
/// tells a client that retries nothing that its request was wrong, and hides a full disk.
fn staging_answer(error: anyhow::Error) -> Result<Answer> {
    if error.downcast_ref::<SessionFull>().is_some() {
        Ok(Answer::TooLarge(format!("{error:#}")))
    } else if error.downcast_ref::<SessionGivenUp>().is_some() {
        Ok(Answer::Conflict(format!("{error:#}")))
    } else if error.is::<NoSuchSession>()
        || error.is::<InvalidSessionName>()
        || error.is::<InvalidBundleRecord>()
    {
        Ok(Answer::Refused(format!("{error:#}")))
    } else {
        Err(error)
    }
}

/// The answer to a push that was committed, or refused.
///
/// A branch the identity may not move is [`Answer::Forbidden`] - the rule refused it, and the
/// client can only ask its admin. A refusal of the request itself - the refs this push
/// expected are not the ones the repository has, the commit it moves a ref to is not here, a
/// record it names does not match its name - is [`Answer::Conflict`]: the client's next step
/// is a transfer, not a corrected request.
///
/// What is left is this server failing to write: a full disk, a read-only mount, a lock file
/// it may not create. `arche pull` does not make any of that better, and answering `409`
/// told the client to run exactly that while the failure stayed - so it is an error here,
/// which the transport answers `500` (the same judgement [`staging_answer`] and
/// [`created_answer`] make). The two are told apart by the cause of the failure, not by its
/// text: an I/O error anywhere in the chain is the machine's problem.
fn push_answer(result: Result<()>) -> Result<Answer> {
    match result {
        Ok(()) => Ok(Answer::Body(AnswerBody::bounded(Vec::new()))),
        Err(error) if error.downcast_ref::<ProtectedBranch>().is_some() => {
            Ok(Answer::Forbidden(format!("{error:#}")))
        }
        Err(error) if failure_is_io(&error) => Err(error),
        Err(error) => Ok(Answer::Conflict(format!("{error:#}"))),
    }
}

/// Whether an I/O failure is the cause of `error`.
///
/// The write paths of a push (`Repository::write_guard`, `publish_incoming`,
/// `update_refs_transaction`) fail either with their own message - a ref that moved, a
/// commit that is not here - or by wrapping the `std::io::Error` of the write that did not
/// happen. Only the second kind is the server's own problem, and it is the only kind that
/// carries an `io::Error` in its chain.
fn failure_is_io(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
}

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use crate::answers::{CommentsAnswer, comments_import_with};
    use crate::body::{HeldBytes, MAX_IN_FLIGHT_ANSWERS};
    use crate::routes::{Answer, Ask, Repositories, answer};
    use crate::session::PushSessions;
    use crate::stdio::StdioIdentity;
    use crate::tests::stdio_session;
    use arche_core::Repository;
    use arche_core::pack::{PushBundle, encode_bundle};
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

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

    /// A comment store travels whole, so the answer to a `PUT /<repo>/comments` is the merged
    /// table and is bounded like one - and a store that cannot be answered is not written for the
    /// request that asks. `413`/`503` used to be answered after `import_comments` had merged and
    /// written the request's table, so a table past `MAX_ANSWER_BODY` (and a store only ever
    /// grows) was written on every attempt and answered `413` for ever after, and a `503` - which
    /// a client retries unaltered - was a request that had already merged. A store already past
    /// the bound, and a request the process has no room for, are both still refused with the
    /// store untouched ([`comments_import_with`]).
    #[test]
    fn a_comment_import_that_cannot_be_answered_writes_nothing() {
        let root = TempDir::new().unwrap();
        let repo = Repository::init(root.path().join("app")).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("init", true).unwrap();
        repo.comment_add("technical/app", "a comment this store carries")
            .unwrap();
        let before = repo.export_comments().unwrap();
        let repositories = Repositories::new(
            root.path().to_path_buf(),
            Arc::new(PushSessions::with_idle(Duration::from_secs(60))),
            Arc::from([String::from("main")]),
        );

        // A second store with a comment this end does not have: merging it would write.
        let other = Repository::init(root.path().join("other")).unwrap();
        other.create_technical_system("app").unwrap();
        other.add_all().unwrap();
        other.commit_index("init", true).unwrap();
        other
            .comment_add("technical/app", "a comment only the other store carries")
            .unwrap();
        let incoming = other.export_comments().unwrap();

        // The process has no room for the answer: `503`, which a client sends again
        // unchanged - so nothing may have been written. The route is the one that decides
        // this, and the store is read back after it answered.
        let full = Arc::new(HeldBytes::new(1));
        let refused = answer(
            &repositories,
            &Ask {
                method: "PUT",
                path: "/app/comments",
                body: &incoming,
                admin: true,
                answers: &full,
            },
        )
        .unwrap();
        assert!(
            matches!(&refused, Answer::Busy(text) if text.contains("in flight")),
            "a comment import with no room for its answer was not answered as busy"
        );
        assert_eq!(
            repo.export_comments().unwrap(),
            before,
            "a comment import answered 503 was written anyway"
        );

        // The same judgement under a bound a test can fill: this store is already larger than
        // one answer of that size may carry, so it is `413` whatever the request holds - and the
        // store is the one that was here before the request, not one the refusal left behind.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let refused = comments_import_with(&repo, &incoming, &room, before.len() - 1).unwrap();
        assert!(
            matches!(&refused, CommentsAnswer::TooLarge),
            "a comment store past the answer bound was not refused"
        );
        assert_eq!(
            repo.export_comments().unwrap(),
            before,
            "a comment import that was refused for its size was written anyway"
        );

        // What fits is written and answered, and the room it took is given back when the
        // answer is dropped - not kept at the upper bound it was counted at.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let Answer::Body(body) = answer(
            &repositories,
            &Ask {
                method: "PUT",
                path: "/app/comments",
                body: &incoming,
                admin: true,
                answers: &room,
            },
        )
        .unwrap() else {
            panic!("a comment import that fits one answer was not answered");
        };
        let merged = body.as_bytes().to_vec();
        assert_eq!(
            repo.export_comments().unwrap(),
            merged,
            "the answer to a comment import is not the table that was written"
        );
        assert_eq!(
            repo.comment_list(None, arche_core::CommentFilter::default())
                .unwrap()
                .len(),
            2,
            "the request's comment was not merged into the store"
        );
        drop(body);
        let mut whole_room_again = room.watch();
        assert!(
            whole_room_again.count(MAX_IN_FLIGHT_ANSWERS),
            "the room the answer took was not given back"
        );
    }

    /// A comment store travels whole, so a client sends the comments the store already holds back
    /// as well as the ones it added: the merged table is then the table that was here, and it has
    /// to fit because *it* does - not because the two tables together did. Judged by
    /// `local + incoming`, a `fetch` that sent its own table back to a store of the same size was
    /// answered `413` although the merged table was the stored one and `GET comments` answered it;
    /// nothing was written either (a subset changes nothing), so no retry could ever succeed.
    #[test]
    fn a_comment_import_the_store_already_holds_is_answered_with_the_table_it_is() {
        let root = TempDir::new().unwrap();
        let repo = Repository::init(root.path().join("app")).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("init", true).unwrap();
        repo.comment_add("technical/app", "a comment the store carries")
            .unwrap();
        let table = repo.export_comments().unwrap();
        let repositories = Repositories::new(
            root.path().to_path_buf(),
            Arc::new(PushSessions::with_idle(Duration::from_secs(60))),
            Arc::from([String::from("main")]),
        );

        // The bound is the table's own size: this answer fits it exactly, and the two tables
        // together do not - which is the state a client that sends back everything it has is in.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let answered = comments_import_with(&repo, &table, &room, table.len()).unwrap();
        let CommentsAnswer::Body(body) = answered else {
            panic!("a comment import the store already holds was not answered");
        };
        assert_eq!(
            body.as_bytes(),
            table.as_slice(),
            "the answer to a comment import that changed nothing is not the table it is"
        );
        assert_eq!(
            repo.export_comments().unwrap(),
            table,
            "a comment import that changed nothing was written"
        );

        // The same request through the route a client sends, so the judgement the transports
        // share is the one the request is answered under.
        let Answer::Body(body) = answer(
            &repositories,
            &Ask {
                method: "PUT",
                path: "/app/comments",
                body: &table,
                admin: true,
                answers: &room,
            },
        )
        .unwrap() else {
            panic!("a comment import the store already holds was not answered");
        };
        assert_eq!(body.as_bytes(), table.as_slice());
        assert_eq!(repo.export_comments().unwrap(), table);
    }

    /// The one `413` a comment import answers after a write: the merge itself carried the store
    /// past the bound, because the request holds a comment this repository did not have. The
    /// store is read, merged and answered through the one merge `arche-core` offers, which writes
    /// as it merges, so that table is written and then refused - the case is recorded here so the
    /// trade-off is a decision and not an accident ([`comments_import_with`]).
    #[test]
    fn a_comment_import_that_carries_the_store_past_the_bound_is_written_and_refused() {
        let root = TempDir::new().unwrap();
        let repo = Repository::init(root.path().join("app")).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("init", true).unwrap();
        repo.comment_add("technical/app", "a comment this store carries")
            .unwrap();
        let before = repo.export_comments().unwrap();

        let other = Repository::init(root.path().join("other")).unwrap();
        other.create_technical_system("app").unwrap();
        other.add_all().unwrap();
        other.commit_index("init", true).unwrap();
        other
            .comment_add("technical/app", "a comment only the other store carries")
            .unwrap();
        let incoming = other.export_comments().unwrap();

        // A bound the store fits and the merged table does not: the merge is what goes over it.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let refused = comments_import_with(&repo, &incoming, &room, before.len()).unwrap();
        assert!(
            matches!(&refused, CommentsAnswer::TooLarge),
            "a merge that carried the store past the answer bound was answered with it"
        );
        assert_ne!(
            repo.export_comments().unwrap(),
            before,
            "the merge this branch names is one that wrote"
        );
        assert_eq!(
            repo.comment_list(None, arche_core::CommentFilter::default())
                .unwrap()
                .len(),
            2,
            "the request's comment was not merged into the store"
        );
        // The room the doomed answer was counted at comes back with it.
        let mut whole_room_again = room.watch();
        assert!(
            whole_room_again.count(MAX_IN_FLIGHT_ANSWERS),
            "the room the refused answer took was not given back"
        );
    }
}
