//! What both transports answer: the ref listing, the record listing, one record, a comment store.
//!
//! Three of those answers are the repository's size and not the request's - a listing names
//! every record a repository can serve, a ref listing every branch, and a record can be a pack,
//! which is a record set - so both transports build them under one rule: a listing is answered
//! a page at a time ([`listing_answer`]), and an answer that belongs to the repository is counted
//! against the room the process has for answers ([`HeldBytes`]) and bounded by what one answer
//! may carry ([`MAX_ANSWER_BODY`]). What a request asks for never decides how much of the
//! process an answer takes. The comment store is the same shape - a table that belongs to the
//! store and travels whole ([`comments_answer`]) - so it is answered under that rule too, which
//! is why the rule lives here rather than in one transport's routes.

use std::sync::Arc;

use anyhow::{Context, Result};
use arche_core::Repository;
use arche_core::protocol::{
    LISTING_PAGE_BYTES, decode_query_value, listing_page, valid_record_path, validate_branch_name,
};

use crate::body::{AnswerBody, HeldBytes, MAX_ANSWER_BODY, MAX_IN_FLIGHT_ANSWERS};

/// What one ref listing answers.
pub(crate) enum RefListing {
    /// The listing, and the room it holds of the process until it has been written.
    Body(AnswerBody),
    /// The repository names more branches than one answer may carry.
    TooLarge,
    /// The process is holding as much answer as it may right now.
    Busy,
}

/// The refs this repository names, one line per branch: `<branch>\t<hash>`.
///
/// The one implementation of the ref listing: HTTP answers it as the body, stdio adds
/// its `END` line to it.
///
/// How many branches a repository has is the repository's, so the answer is built against the
/// room the process has for answers and bounded by what one answer may carry - the same rule
/// the record listing is answered under, and the one a record is read under
/// ([`record_answer`]). A repository past either bound is refused with the sentence
/// [`too_large_message`] (or [`answer_room_message`]) gives, instead of the process holding a
/// listing whose size belongs to the repository.
pub(crate) fn ref_listing_answer(
    repo: &Repository,
    answers: &Arc<HeldBytes>,
) -> Result<RefListing> {
    ref_listing_answer_with(repo, answers, MAX_ANSWER_BODY)
}

/// [`ref_listing_answer`] under a bound the caller chooses, so a test can fill one.
pub(crate) fn ref_listing_answer_with(
    repo: &Repository,
    answers: &Arc<HeldBytes>,
    bound: usize,
) -> Result<RefListing> {
    let mut held = answers.watch();
    let mut body = String::new();
    // One read per ref, and a branch another client deletes while the listing is made
    // is a branch this listing does not have: see `Repository::branch_refs`.
    for (branch, hash) in repo.branch_refs()? {
        let line = format!("{branch}\t{}\n", hash.to_hex());
        if body.len() + line.len() > bound {
            return Ok(RefListing::TooLarge);
        }
        if !held.count(line.len()) {
            return Ok(RefListing::Busy);
        }
        body.push_str(&line);
    }
    Ok(RefListing::Body(AnswerBody::held(body.into_bytes(), held)))
}

/// What one record-listing request asks for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ListingRequest<'a> {
    /// One page of the listing: the names after the cursor (`None` for the first page),
    /// and the marker that says whether the listing goes on.
    Page { after: Option<&'a str> },
    /// The whole listing, as a client that does not page reads it.
    Whole,
}

/// The answer to one record-listing request.
pub(crate) enum ListingAnswer {
    /// One page: the names of it, then the marker line that says whether the listing
    /// goes on ([`listing_page`]). The page is the whole answer, marker included, so
    /// nothing after it belongs to it.
    Page(String),
    /// The whole listing: every name, and nothing after them. The transport frames it
    /// (stdio ends it with `END`), because a client that reads a whole listing expects
    /// to see the end of it.
    Whole(String),
    /// This repository has no such branch: there is nothing of it to list.
    MissingBranch,
    /// The branch name of the request is not one a repository can have.
    InvalidBranch(String),
    /// The request asked for the whole listing and it does not fit one answer.
    TooLarge,
}

/// The one implementation of a record listing.
///
/// Both transports and all four commands that read a listing go through this: HTTP
/// `GET /files` (a page when the client names a cursor, the whole listing when it does
/// not) and stdio `PAGELIST` and `LIST`.
///
/// A listing names every record a repository can serve, so its size is the repository's
/// and not the answer's: every answer here is bounded by [`LISTING_PAGE_BYTES`]. A page
/// is cut out of the shared listing ([`listing_page`]), and a whole listing is answered
/// only while it fits the same budget - the form exists for a client that does not page,
/// and a listing that does not fit it is refused instead of being held and sent, so that
/// no answer (on either transport) is bounded by the repository.
pub(crate) fn listing_answer(
    repo: &Repository,
    branch: Option<&str>,
    request: ListingRequest<'_>,
) -> Result<ListingAnswer> {
    listing_with(repo, branch, request, LISTING_PAGE_BYTES)
}

/// [`listing_answer`] under a budget the caller chooses, so a test can fill one.
pub(crate) fn listing_with(
    repo: &Repository,
    branch: Option<&str>,
    request: ListingRequest<'_>,
    budget: usize,
) -> Result<ListingAnswer> {
    // A branch name is a path segment of a ref and a value that crossed the wire, so it
    // is checked once here, for every transport that asks about one.
    let branch = match branch.filter(|branch| !branch.is_empty()) {
        Some(branch) => match validate_branch_name(branch) {
            Ok(()) => Some(branch),
            Err(error) => return Ok(ListingAnswer::InvalidBranch(format!("{error:#}"))),
        },
        None => None,
    };
    // The listing reads the branch itself and says so, so a branch another client
    // deletes while the ref listing was made cannot turn into a failed request here.
    let listing = match branch {
        Some(branch) => match repo.branch_record_listing(branch)? {
            Some(listing) => listing,
            None => return Ok(ListingAnswer::MissingBranch),
        },
        None => repo.all_record_listing()?,
    };
    match request {
        // The cursor names a place in a sorted listing, so the page is cut where the
        // cursor is (`RecordListing::iter_after`) instead of after walking the names
        // before it: a page then costs the names it carries, whatever the page number.
        ListingRequest::Page { after } => Ok(ListingAnswer::Page(
            listing_page(listing.iter_after(after), after, budget).0,
        )),
        ListingRequest::Whole => {
            let mut body = String::new();
            for name in listing.iter() {
                if body.len() + name.len() + 1 > budget {
                    return Ok(ListingAnswer::TooLarge);
                }
                body.push_str(name);
                body.push('\n');
            }
            Ok(ListingAnswer::Whole(body))
        }
    }
}

/// What one request for a record answers.
pub(crate) enum RecordAnswer {
    /// The record, and the room it holds of the process until it has been written.
    Body(AnswerBody),
    /// This repository does not have that name.
    Missing,
    /// The name is not one a record is stored under: the request's own mistake
    /// ([`INVALID_RECORD_NAME`]), and nothing this server tried to read.
    InvalidName,
    /// The record is larger than one answer may carry ([`MAX_ANSWER_BODY`]).
    TooLarge,
    /// The process is holding as much answer as it may right now.
    Busy,
}

/// The sentence a client gets for a name that is not one a record is stored under.
///
/// One sentence for both transports, because the answer is one: the request named something
/// that is not a path under `.arche` (`valid_record_path`), so it is answered `400` over HTTP
/// and with this `ERR` line over stdio. A record this server fails to *read* is a different
/// answer and does not come from here: it is an error ([`record_answer`]), which both
/// transports answer as this server's failure.
pub(crate) const INVALID_RECORD_NAME: &str = "invalid record path";

/// One record's bytes.
///
/// The name comes from the other end, and it is the last place before it becomes a path
/// under `.arche`: checked here, once, for both transports. A name that is not one a record is
/// stored under is the request's answer ([`RecordAnswer::InvalidName`]); everything left is
/// this server reading what the name addresses - a loose file, or a record inside a pack, with
/// the pack's index - so a failure there is an `Err`, which is this server's failure on both
/// transports and never the request's.
///
/// A record is not one request's worth of bytes: it can be a pack, which is a record set
/// (`Repository::read_record`), so the record is read a piece at a time and each piece is
/// counted against the room the process has for answers - and against what one answer may
/// carry - before it becomes part of the answer. A record past either bound is answered with
/// [`too_large_message`] or [`answer_room_message`] and the read stops where it is, instead of
/// the repository's size becoming an allocation the process did not account for.
pub(crate) fn record_answer(
    repo: &Repository,
    relative: &str,
    answers: &Arc<HeldBytes>,
) -> Result<RecordAnswer> {
    record_with(repo, relative, answers, MAX_ANSWER_BODY)
}

/// [`record_answer`] under a bound the caller chooses, so a test can fill one.
pub(crate) fn record_with(
    repo: &Repository,
    relative: &str,
    answers: &Arc<HeldBytes>,
    bound: usize,
) -> Result<RecordAnswer> {
    if !valid_record_path(relative) {
        return Ok(RecordAnswer::InvalidName);
    }
    let mut held = answers.watch();
    let mut bytes = Vec::new();
    let mut refused = None;
    let here = repo.read_record(relative, &mut |piece| {
        if bytes.len() + piece.len() > bound {
            refused = Some(RecordAnswer::TooLarge);
            return Ok(false);
        }
        if !held.count(piece.len()) {
            refused = Some(RecordAnswer::Busy);
            return Ok(false);
        }
        bytes.extend_from_slice(piece);
        Ok(true)
    })?;
    if !here {
        return Ok(RecordAnswer::Missing);
    }
    Ok(match refused {
        Some(answer) => answer,
        None => RecordAnswer::Body(AnswerBody::held(bytes, held)),
    })
}

/// What one comment-store answer is.
pub(crate) enum CommentsAnswer {
    /// The store's table, and the room it holds of the process until it has been written.
    Body(AnswerBody),
    /// The table is larger than one answer may carry ([`MAX_ANSWER_BODY`]).
    TooLarge,
    /// The process is holding as much answer as it may right now.
    Busy,
}

/// The one implementation of a comment-store answer.
///
/// A comment store travels whole - a fetch merges the other end's table, and a push writes its
/// answer back with the one it has - so how large the answer is belongs to the store and not to
/// the request. It is built as a table inside the store ([`Repository::export_comments`],
/// [`Repository::import_comments`]), so what one answer may carry and what the process has room
/// for are asked of the table once it exists. The bounds are the ones a ref listing
/// ([`ref_listing_answer`]) and a record ([`record_answer`]) are answered under, and they are
/// asked here so that both transports answer one table the same way: an over-large table is refused
/// over stdio as well as over HTTP, instead of being written out whole because a stdio session
/// builds it in memory anyway.
pub(crate) fn comments_answer(bytes: Vec<u8>, answers: &Arc<HeldBytes>) -> CommentsAnswer {
    comments_with(bytes, answers, MAX_ANSWER_BODY)
}

/// [`comments_answer`] under a bound the caller chooses, so a test can fill one.
pub(crate) fn comments_with(
    bytes: Vec<u8>,
    answers: &Arc<HeldBytes>,
    bound: usize,
) -> CommentsAnswer {
    if bytes.len() > bound {
        return CommentsAnswer::TooLarge;
    }
    let mut held = answers.watch();
    if !held.count(bytes.len()) {
        return CommentsAnswer::Busy;
    }
    CommentsAnswer::Body(AnswerBody::held(bytes, held))
}

/// `PUT /<repo>/comments` and stdio's `COMMENTS <len>`: merge the table a request carries into
/// this repository's store, and answer with the merged one.
///
/// The answer is the merged table, so it is bounded like one ([`comments_answer`]) - and the
/// store is not written for a request that can be seen to have no answer: a store already past
/// [`MAX_ANSWER_BODY`] is refused (`413`) before the merge, and a request the process has no room
/// for is refused (`503`) before it, so those two wrote nothing and may be sent again (design.md
/// §14.3 puts `503` at exactly that, and a client retries it unaltered). The third refusal is the
/// merge itself: a table a merge carried past the bound is written before it can be judged, and is
/// answered `413` as the table it made - the one case stated with the rule below
/// ([`comments_import_with`]), and one that sending the request again does not change. Writing
/// first made every refusal that way: a table that had grown past [`MAX_ANSWER_BODY`] - and a
/// comment store only ever grows - was merged into the repository and then answered `413`, so
/// every comment sync of that repository failed *after* its bytes landed, with no request that
/// could ever succeed.
///
/// The rule is here beside [`comments_answer`] for the same reason that one is: both transports
/// send the command (HTTP as a request, stdio as its own line), so both take the judgement from
/// one place instead of each writing the store and then asking whether it can be answered.
pub(crate) fn comments_import(
    repo: &Repository,
    body: &[u8],
    answers: &Arc<HeldBytes>,
) -> Result<CommentsAnswer> {
    comments_import_with(repo, body, answers, MAX_ANSWER_BODY)
}

/// [`comments_import`] under a bound the caller chooses, so a test can fill one.
///
/// How large the merged table will be is not known before the merge, and `local + incoming` is
/// only an upper bound on it: one record per comment either end has, each written once. Judging
/// the answer by that bound refused requests whose answer would have fitted - a store that
/// already holds the incoming comments merges to the table it is, and that is the common case,
/// because a comment store travels whole (a `fetch`, and a push whose answer is written back,
/// send back everything the other end already has) - so it is not what is judged here. The bound
/// is asked of the store and of the merge instead:
///
/// - a store that is already past `bound` is refused before anything is written: `GET comments`
///   refuses that table as it is, and a merge can only add to it, so no request could leave this
///   repository with a table it can answer;
/// - the room for the upper bound is claimed before the merge, so a [`CommentsAnswer::Busy`] is a
///   request that wrote nothing; it is narrowed to what the merge produced before the answer
///   travels ([`HeldBytesCount::give_back`]);
/// - the merged table is then judged by its own length, so a table that fits is answered however
///   large the two tables were together. The one `413` that follows a write is the merge that
///   itself carried the store past `bound` - a comment this end did not have - and that is the
///   one case the merge cannot be judged on in advance: the store is read, merged and answered
///   through the only merge `arche-core` offers, which writes as it merges.
pub(crate) fn comments_import_with(
    repo: &Repository,
    body: &[u8],
    answers: &Arc<HeldBytes>,
    bound: usize,
) -> Result<CommentsAnswer> {
    let local = repo.export_comments()?;
    if local.len() > bound {
        // The table this store holds cannot be answered at all, and a merge only adds to it:
        // refused before the room is asked for and before a byte is written, so a client cannot
        // grow a store past what it could ever read back.
        return Ok(CommentsAnswer::TooLarge);
    }
    // What the merge may hold, counted before those bytes exist: a request the process has no
    // room for is answered `503` with this repository's store untouched.
    let most = local.len() + body.len();
    let mut held = answers.watch();
    if !held.count(most) {
        return Ok(CommentsAnswer::Busy);
    }
    let merged = repo.import_comments(body, false)?;
    if merged.len() > bound {
        // The merge itself carried the store past the bound, so the table that is written is one
        // no answer may carry. Nothing is answered, and the room counted above comes back with
        // `held`; that table is the one every later answer refuses, and this is the only `413`
        // that is answered after a write.
        return Ok(CommentsAnswer::TooLarge);
    }
    // The estimate above is what the merge may hold, and the answer holds what it did: the
    // room is narrowed to the bytes that travel, and not kept at the estimate.
    held.give_back(most.saturating_sub(merged.len()));
    Ok(CommentsAnswer::Body(AnswerBody::held(merged, held)))
}

/// The sentence a client gets for an answer it asked for that is larger than one answer may
/// carry.
///
/// One sentence for both transports, because the answer is one: the size of what was asked for
/// is the repository's - a pack that is a record set, a repository with more branches than one
/// answer holds - and no request of any size changes that. HTTP sends it as the body of its
/// `413` and stdio as its `ERR` line ([`crate::routes::Answer::TooLarge`]).
pub(crate) fn too_large_message() -> String {
    format!(
        "the answer is larger than {MAX_ANSWER_BODY} bytes, which is more than one answer may carry"
    )
}

/// The sentence a client gets when the process is holding as much answer as it may.
///
/// Nothing was truncated and nothing is queued: the room is given back as the answers being
/// written are written, so the same request can be sent again - and that is what the status
/// says (`503`, [`crate::routes::Answer::Busy`]).
pub(crate) fn answer_room_message() -> String {
    format!("more than {MAX_IN_FLIGHT_ANSWERS} bytes of answer in flight")
}

/// The `key=value` pairs of one request's query, split once on `=`.
///
/// This is the one place a request's query is split: a record listing ([`listing_query`]),
/// `POST /repos`'s `name` and `source`, and the `?push=` of a record write all read their
/// values through this and [`query_value`], so the rule "a pair without `=` is not a value"
/// is written once instead of once per route.
pub(crate) fn query_pairs(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query.split('&').filter_map(|pair| pair.split_once('='))
}

/// One query value, decoded, or the malformed request it is.
///
/// The value is the client's text - `&`, `=`, `#` and `%` are legal in a branch name, a
/// repository name and a source URL - so it is decoded here, and a value that is not valid
/// percent-encoding is a malformed request with the one sentence a client of either transport
/// reads. This is the only place that sentence is written.
pub(crate) fn query_value(key: &str, value: &str) -> Result<String> {
    decode_query_value(value)
        .with_context(|| format!("query parameter {key} is not correctly encoded"))
}

/// The `branch` and `after` a record listing was asked with, decoded.
///
/// A branch name is a path segment and a query value at once: `&`, `=`, `#` and
/// `%` are legal in one (`validate_branch_name` does not refuse them), so the name
/// is percent-encoded by the client and decoded here. A route that used the raw
/// text would answer about another branch - or lose the `after=` behind a `#` -
/// and the answer would be wrong without being an error. A value that is not valid
/// percent-encoding is a malformed request, not a name that happens to differ.
pub(crate) fn listing_query(query: &str) -> Result<(Option<String>, Option<String>)> {
    let mut branch = None;
    let mut after = None;
    for (key, value) in query_pairs(query) {
        let value = query_value(key, value)?;
        match key {
            "branch" => branch = Some(value),
            "after" => after = Some(value),
            _ => {}
        }
    }
    Ok((branch, after))
}

/// The message a client gets for a listing it asked for whole and does not fit.
///
/// One sentence for both transports, because the answer is one: a listing whose size is
/// the repository's size is what paging exists to avoid, and the client that asked for it
/// has to ask page by page instead. HTTP sends it as the body of its `413` and stdio as
/// its `ERR` line ([`crate::routes::Answer::TooLarge`]), so it is written once.
pub(crate) fn listing_too_large_message() -> String {
    format!(
        "the record listing is larger than {LISTING_PAGE_BYTES} bytes; read it a page at a time"
    )
}

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use crate::answers::{
        CommentsAnswer, ListingAnswer, ListingRequest, RecordAnswer, RefListing, comments_with,
        listing_with, record_with, ref_listing_answer_with,
    };
    use crate::body::{HeldBytes, MAX_ANSWER_BODY, MAX_IN_FLIGHT_ANSWERS};
    use arche_core::Repository;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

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
        let RecordAnswer::Body(body) =
            record_with(&repo, relative, &room, MAX_ANSWER_BODY).unwrap()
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
                ref_listing_answer_with(&repo, &room, 1).unwrap(),
                RefListing::TooLarge
            ),
            "a ref listing larger than one answer may be was answered"
        );

        // The process has no room for it: the same answer a record that does not fit gets.
        let full = Arc::new(HeldBytes::new(1));
        assert!(
            matches!(
                ref_listing_answer_with(&repo, &full, MAX_ANSWER_BODY).unwrap(),
                RefListing::Busy
            ),
            "a ref listing was built with no room for it"
        );

        // The listing itself is the lines of the branches, and it is answered while it fits.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let RefListing::Body(body) =
            ref_listing_answer_with(&repo, &room, MAX_ANSWER_BODY).unwrap()
        else {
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
        let CommentsAnswer::Body(body) = comments_with(table.clone(), &room, MAX_ANSWER_BODY)
        else {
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
}
