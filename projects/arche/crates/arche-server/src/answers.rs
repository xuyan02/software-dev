//! What both transports answer: the ref listing, the record listing, one record, a comment store.
//!
//! Two of those answers are the repository's size and not the request's - a listing names every
//! record a repository can serve, a ref listing every branch, and a record can be a pack, which
//! is a record set - so both transports build them under one rule: a listing is answered a page
//! at a time ([`listing_answer`]), and an answer that belongs to the repository is counted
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
pub(crate) fn ref_listing(repo: &Repository, answers: &Arc<HeldBytes>) -> Result<RefListing> {
    ref_listing_with(repo, answers, MAX_ANSWER_BODY)
}

/// [`ref_listing`] under a bound the caller chooses, so a test can fill one.
pub(crate) fn ref_listing_with(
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
/// is cut from the shared listing ([`crate::listing`]), and a whole listing is answered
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
/// ([`ref_listing`]) and a record ([`record_answer`]) are answered under, and they are asked
/// here so that both transports answer one table the same way: an over-large table is refused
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
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = decode_query_value(value)
            .with_context(|| format!("query parameter {key} is not correctly encoded"))?;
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
