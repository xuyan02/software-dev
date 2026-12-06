//! What a transport is: the two steps that talk to the other end - one page of a
//! listing, one record - and the encoding rules both transports share.
//!
//! The transfer above them (`crate::fetch::fetch_over`) walks the listing, decides what
//! to carry, publishes and points the refs, and asks a transport only for those two steps,
//! so a protocol cannot grow a second copy of the rules that decide what a transfer does.
//! A transport is `http` or `ssh`; what is here is what both of them answer with: how a
//! page is counted and cut, how a listing names its records, and the bounds on what one
//! answer may cost.

use std::collections::{HashSet, VecDeque};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use arche_core::CommitHash;
use arche_core::protocol::{encode_query_value, valid_record_path, validate_branch_name};

pub(crate) mod http;
pub(crate) mod ssh;

/// How many pages one record listing may have.
///
/// A page is bounded, but how many of them a listing has is the remote's answer as
/// well: the transfer asks for the page the last one named, so a remote that keeps
/// answering "there is more" - an older version, a third-party implementation of
/// `?after=`/`PAGELIST`, a buggy `serve` - would otherwise decide how long a
/// `fetch`, `pull` or `clone` runs, and the transfer would never return. Like
/// [`crate::fetch::MAX_RELISTS`], the budget is not a limit on the repositories a
/// remote may hold: a page carries up to `LISTING_PAGE_BYTES` of names, so this many
/// pages is far more names than a repository of records has, and it is only reached by
/// a remote that does not end its listing.
pub(crate) const MAX_LISTING_PAGES: usize = 1024;

/// The largest body the client accepts from the other end.
///
/// Every framed answer declares its length - `OK <len>` on stdio, a
/// `Content-Length` over HTTP - and that length belongs to the other end: a
/// server whose framing is buggy, an older version, a proxy that rewrites a
/// response or a corrupted stream can name an amount unrelated to the bytes that
/// follow. The declared number must not become an allocation before it is
/// bounded: over-allocating either waits for bytes that never come, or fails the
/// allocation, and an allocation failure in Rust aborts the process - no error is
/// returned, so [`crate::fetch::FetchStaging`]'s `Drop` never runs and the staging area
/// and its lease stay behind until a later `sweep_incoming`.
///
/// The limit is the one the server puts on a request body
/// (`MAX_REQUEST_BODY`), because one push bundle is the largest thing the two
/// sides exchange.
pub(crate) const MAX_RESPONSE_BODY: usize = 128 * 1024 * 1024;

/// Most bytes one record or branch name in a listing may occupy.
///
/// A recorded name is a hash and a fanout directory - under a hundred bytes - and
/// a branch name is bounded by [`validate_branch_name`] and the ref path it
/// becomes. The limit is what keeps one line from deciding how much memory the
/// client holds while it reads a listing; a longer line is a peer that is not
/// speaking the protocol, not a name to carry.
pub(crate) const MAX_LISTED_NAME: usize = 4 * 1024;

/// Most bytes one listing answer may carry.
///
/// A listing names every record the remote can serve, so how long it is belongs to
/// the remote's repository: a clone of a big repository lists more names than a
/// small one. This is therefore not a limit on the repositories a remote may hold -
/// a server answers one page of a listing at a time, each bounded by
/// [`arche_core::protocol::LISTING_PAGE_BYTES`], and the transfer fetches the
/// records of a page before asking for the next. What is bounded here is one
/// answer: a page, or the whole listing from a server that does not page.
///
/// The answer comes from the other end, and this process holds it before it fetches
/// the first record of it, so an answer over this is refused instead of being read
/// into memory - an allocation failure in Rust aborts, no error is returned, and
/// [`crate::fetch::FetchStaging`]'s `Drop` never runs.
pub(crate) const MAX_LISTING_BODY: usize = 64 * 1024 * 1024;

/// Most bytes the remote's source URL may occupy.
pub(crate) const MAX_SOURCE_BODY: usize = 64 * 1024;

/// Most bytes of the answer that reports a failed request that the client keeps.
///
/// The body of a non-2xx answer is the other end's text: it is kept only for the
/// message the caller reads (a failed push reports it, and looks in it for the answer
/// about a branch that changed). It is bounded like every other body read here, because
/// a body read without a bound runs to EOF and the peer would decide how much this
/// process holds - an allocation failure in Rust aborts, which for a push is a process
/// that dies after the ref update was already sent.
pub(crate) const MAX_ERROR_BODY: usize = 64 * 1024;

/// How many times one request is sent when the server answers `503 Service Unavailable`.
///
/// `arche serve` answers `503` for the three states that are about the process and not
/// about the request ([`ServerBusy`]): every connection slot is in use (`refuse_connection`),
/// the per-process body budget is full (`MAX_IN_FLIGHT_BODIES`), and the push-session table
/// is full (`TooManySessions`). Each of them ends by itself when the work in flight ends,
/// and each of them is answered before anything of the request is done - the connection slot
/// before the request is read, the body budget before its body is taken, the session table
/// before a session is made or a record of the push is staged - so a `503` is the server
/// saying that nothing of this request was done and that it can be sent again unchanged.
/// That is what [`retry_while_busy`] does, and it is the answer the server documents on all
/// three.
pub(crate) const BUSY_ATTEMPTS: usize = 5;

/// How long the client waits before the first of those attempts, doubled for each further
/// one: the five attempts are spread over about three seconds.
///
/// The wait is what gives the server the moment it asked for - a slot frees when the
/// request that holds it ends, and a push session frees when its upload is published or
/// goes idle - and it is bounded because the caller asked for one transfer, not for a
/// client that waits for the server as long as the server likes.
pub(crate) const BUSY_BACKOFF: Duration = Duration::from_millis(200);

/// The `503` a server answered, on the way to the next attempt or as the end of them.
///
/// It is a type rather than the status message because the two are different answers: a
/// `500` is the server failing, and this is the server being busy with normal work and
/// asking to be tried again ([`BUSY_ATTEMPTS`]). The server's own text - `too many
/// connections`, `more than … bytes of request body in flight`, `too many push sessions` -
/// is kept in the message, because it is the only thing that says which of the three it
/// was. [`retry_while_busy`] fills in how many attempts were made and is what a caller sees
/// when they are used up.
#[derive(Debug)]
pub(crate) struct ServerBusy {
    /// What the request was for, worded as the messages of the transport name it.
    what: String,
    /// What the server said was busy, if it answered with anything usable.
    answer: String,
    /// How many times the request was sent.
    attempts: usize,
}

impl ServerBusy {
    /// The answer of the attempt that was just sent.
    pub(crate) fn new(what: &str, answer: String) -> Self {
        Self {
            what: what.to_owned(),
            answer,
            attempts: 1,
        }
    }
}

impl std::fmt::Display for ServerBusy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: the server was busy", self.what)?;
        if !self.answer.is_empty() {
            write!(formatter, " ({})", self.answer)?;
        }
        // The command, not this client, is what can wait longer: an `arche fetch` or
        // `arche push` that ran into a busy server is one a caller - a person, or the
        // step that prepared a workspace - runs again.
        write!(
            formatter,
            "; it answered HTTP 503 to all {} attempts and is asking to be tried again - run \
             the command again",
            self.attempts
        )
    }
}

impl std::error::Error for ServerBusy {}

/// Run one request until it is not answered [`ServerBusy`], waiting between the attempts.
///
/// `attempt` sends the request once and answers the busy refusal as the error it is; every
/// other error ends the run as it came, because it is not a "try again" answer. The wait
/// before an attempt is taken here, *after* `attempt` has returned - which is what keeps a
/// wait the remote decides out of a local lock: a caller whose attempt takes something for
/// the length of the attempt (`crate::fetch` reads the remote's refs under
/// `Repository::lock_remote_refs`) gives it back when the attempt returns, so what it holds
/// while the client waits is nothing, and the lock's waiters never pay for the remote's
/// answer.
pub(crate) fn retry_while_busy<T>(mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempts = 1;
    let mut backoff = BUSY_BACKOFF;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(mut error) => {
                // Only a busy answer is tried again: everything else is the request's or the
                // server's failure, and sending it again would only cost the wait.
                let Some(busy) = error.downcast_mut::<ServerBusy>() else {
                    return Err(error);
                };
                if attempts == BUSY_ATTEMPTS {
                    // What the caller reads: which request, what the server was busy with,
                    // and that every attempt was spent.
                    busy.attempts = attempts;
                    return Err(error);
                }
                thread::sleep(backoff);
                backoff *= 2;
                attempts += 1;
            }
        }
    }
}

/// Count one page against the pages one listing may have.
///
/// Running out of the budget is a failed transfer, as with
/// [`crate::fetch::MAX_RELISTS`]: a remote that does not end its listing is one this
/// transfer cannot finish, and a transfer that stopped reading pages would end
/// "successfully" with refs it was supposed to move left where they were.
pub(crate) fn count_listing_page(pages: &mut usize) -> Result<()> {
    *pages += 1;
    if *pages > MAX_LISTING_PAGES {
        bail!("fetch: the listing did not end after {MAX_LISTING_PAGES} pages");
    }
    Ok(())
}

/// Where the next page of a listing starts, checked against the page just read.
///
/// The cursor is the remote's name for a place in its listing, and a listing is
/// sorted: the next cursor has to be past the one the page was asked with, or the
/// page names nothing new and the transfer would ask for it again for ever. A page
/// whose cursor does not move is therefore a peer that is not ending its listing,
/// and the transfer fails instead of following it. See [`MAX_LISTING_PAGES`].
pub(crate) fn next_listing_cursor(
    after: Option<&str>,
    next: Option<String>,
) -> Result<Option<String>> {
    let Some(cursor) = next else {
        return Ok(None);
    };
    if let Some(after) = after
        && cursor.as_str() <= after
    {
        bail!(
            "fetch: the remote answered the page after {after:?} with the cursor {cursor:?}, \
             which is not past it"
        );
    }
    Ok(Some(cursor))
}

/// One `name<TAB>hash` line of a ref listing.
///
/// The name is a branch name this end turns into a ref path -
/// `refs/remotes/origin/{name}`, and `refs/heads/{name}` for a clone - so it is
/// checked here, where the other end's text stops being text. `Path::join` keeps
/// `..`, so a listing line naming `../../../HEAD` would otherwise be written as
/// `.arche/HEAD` instead of a remote-tracking ref.
fn remote_ref(branch: &str, hash: &str) -> Result<(String, CommitHash)> {
    validate_branch_name(branch)
        .with_context(|| format!("remote listed an invalid branch name {branch}"))?;
    Ok((branch.to_owned(), CommitHash::from_hex(hash)?))
}

/// Parse the `name<TAB>hash` lines of a ref listing.
///
/// A ref listing is a listing like the record one: the lines come from the other
/// end, so one line may not be longer than [`MAX_LISTED_NAME`] and the listing as a
/// whole is bounded by the body it arrives in ([`MAX_LISTING_BODY`]). Both transports
/// answer with the same lines, so the rule lives here and not in either encoding.
pub(crate) fn listed_refs<'a>(
    lines: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<(String, CommitHash)>> {
    let mut refs = Vec::new();
    for line in lines {
        if line.len() > MAX_LISTED_NAME {
            bail!("remote listed a branch name longer than {MAX_LISTED_NAME} bytes");
        }
        let Some((branch, hash)) = line.split_once('\t') else {
            continue;
        };
        refs.push(remote_ref(branch, hash)?);
    }
    Ok(refs)
}

/// The tip a ref listing names for `branch`, or `None` when it does not name the
/// branch at all.
pub(crate) fn listed_tip(refs: &[(String, CommitHash)], branch: &str) -> Option<CommitHash> {
    refs.iter()
        .find(|(listed, _)| listed.as_str() == branch)
        .map(|(_, hash)| *hash)
}

/// Add the names of a listing page to what the transfer still has to fetch.
///
/// A name that reached this queue once in the page is never queued twice from it,
/// so a server that lists the same record twice in one page cannot make one
/// transfer fetch it twice; a name that does not reach into a record tree is
/// dropped, as in [`listed_record_paths`], because the remote chose it. A listing
/// is sorted and a page names the names after the cursor it was asked for, so a
/// name at or before `after` is one this transfer has already passed - fetched, or
/// decided it has it - and is dropped as well: a page that repeats the names of an
/// earlier page cannot make the transfer download them again. What is left is the
/// names of one page - bounded because the page that brought them is bounded - and
/// one name may not be longer than [`MAX_LISTED_NAME`].
pub(crate) fn extend_pending<'a>(
    pending: &mut VecDeque<String>,
    seen: &mut HashSet<String>,
    names: impl IntoIterator<Item = &'a str>,
    after: Option<&str>,
) -> Result<()> {
    for name in names {
        if !valid_record_path(name) {
            continue;
        }
        if name.len() > MAX_LISTED_NAME {
            bail!("remote listed a record name longer than {MAX_LISTED_NAME} bytes");
        }
        if let Some(after) = after
            && name <= after
        {
            continue;
        }
        if seen.insert(name.to_owned()) {
            pending.push_back(name.to_owned());
        }
    }
    Ok(())
}

/// The record paths a listing names, in the order the remote listed them.
///
/// Every name in a listing is both the URL of a record and the path that record
/// is written to, so a name that does not reach into one of the record trees is
/// dropped rather than fetched or written: a transfer stages inside `.arche`, and
/// a `..` in a name would otherwise let the other end choose the file a fetch
/// overwrites - a ref, a table, `config`, or anything outside the repository.
pub(crate) fn listed_record_paths(listing: &str) -> impl Iterator<Item = &str> {
    listing
        .lines()
        .map(str::trim)
        .filter(|relative| valid_record_path(relative))
}

/// What a record listing request came back with.
pub(crate) enum RecordListing {
    /// The names of one page of the listing, where the next page starts, and
    /// whether the listing covered a single branch.
    Names {
        listing: String,
        next: Option<String>,
        scoped: bool,
    },
    /// The remote does not have that branch: there is nothing of it to carry.
    MissingBranch,
}

/// The path of one page of the record listing, or of every record without
/// `branch`.
///
/// The branch name is the one value here that the user chose, and `&`, `=`, `#`
/// and `%` are all legal in one while meaning something in a URL: concatenated
/// into `?branch=`, `a&b` asks about the branch `a`, `feat#x` sends everything
/// after `#` as a fragment the server never reads, and `100%` is not a valid
/// encoding at all. The name is therefore percent-encoded
/// ([`arche_core::protocol::encode_query_value`]) and decoded by the server, so a
/// listing is about the branch that was asked for. The cursor needs no encoding:
/// it is a record name the remote itself put in the listing (a path of hex under
/// `objects/`, `symbols/` or `commits/`), and sending it as it came keeps a server
/// that reads `?after=` verbatim working.
pub(crate) fn listing_path(base: &str, branch: Option<&str>, after: Option<&str>) -> String {
    let cursor = after.unwrap_or_default();
    match branch {
        Some(branch) => format!(
            "{base}/files?branch={}&after={cursor}",
            encode_query_value(branch)
        ),
        None => format!("{base}/files?after={cursor}"),
    }
}

/// How much of a failed answer a transport may read.
///
/// A non-2xx answer carries the other end's own sentence about the failure, and that
/// sentence is often the only thing a caller can act on: a remote that names no
/// repository says so in words ("... is not an Arche repository", or the unfinished
/// initialisation that has to be run again), and a bare status number points at the
/// wrong end. Reading it is a wait, though - the body ends when the peer sends it, or
/// never - so it is only paid where nothing of this workspace is held, which the caller
/// knows and the transport does not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Failure {
    /// Read the sentence of a failed answer as well, within [`MAX_ERROR_BODY`].
    Explained,
    /// Report the status alone: the request was made while a lock of this workspace was
    /// held, so no wait the remote decides may be spent on it.
    Status,
}

/// What a transfer asks a transport for.
///
/// One `fetch` is read the refs, read a listing page by page, carry the records a
/// page names, read the refs again to see whether a branch moved under the walk,
/// read the source URL and the comment store, then publish the staged records and
/// point the refs. Only two of those steps talk to the other end - a page of the
/// listing, and one record - so those are what a transport provides, and everything
/// above them is [`crate::fetch::fetch_over`].
///
/// The two protocols used to carry their own copy of the whole transfer: the paging
/// rules, the re-list budget, the "branch moved under the walk" restart and the
/// "gone, and a fresh listing still names it" judgement were written once over HTTP
/// and once over stdio, line for line. A rule fixed in one of them stayed broken in
/// the other, and neither copy could be read as "the rule".
pub(crate) trait Transport {
    /// The refs the remote names right now, in one request.
    ///
    /// It is asked once and does not wait: a transfer reads the refs under the lock that
    /// also writes them (`Repository::lock_remote_refs`), and a wait the remote decides must
    /// not be spent inside it, so waiting out a [`ServerBusy`] is the caller's step
    /// ([`retry_while_busy`]) and its attempts are made with the lock released
    /// (`crate::fetch::fetch_over`).
    ///
    /// `failure` says how much of a failed answer the transport may read, and the caller is
    /// the one that knows: the body of a non-2xx answer is a wait whose length the remote
    /// decides too - a peer that sends its headers and then stops leaves the read open until
    /// the client gives up - so it is read only where nothing of this workspace is held
    /// ([`Failure::Explained`]), and a request made inside the ref lock reports the status
    /// alone ([`Failure::Status`]).
    fn refs(&mut self, failure: Failure) -> Result<Vec<(String, CommitHash)>>;

    /// The record listing of `branch` after `after`, or of every record when
    /// `branch` is `None`, one page at a time.
    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing>;

    /// The bytes of one record, or `None` when the remote answers that it does not
    /// have that name.
    ///
    /// The two "not here" answers are the transport's: a `404` over HTTP and
    /// `ERR record not found` on stdio. Anything else is an error, because a
    /// transfer that read a failed request as "the name is gone" would drop the
    /// records it carried.
    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>>;

    /// The source URL the remote records for the repository, if any.
    fn source(&mut self) -> Result<Option<String>>;

    /// The remote's comment store, if it has one.
    fn comments(&mut self) -> Result<Option<Vec<u8>>>;

    /// End the session, before the records are published.
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

pub(crate) fn is_ssh(url: &str) -> bool {
    url.starts_with("ssh://")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A branch name is a query value, and `&`, `=`, `#` and `%` are legal in one
    /// while meaning something else in a URL: concatenated into the request, `a&b`
    /// asks about the branch `a`, `feat#x` sends `branch=feat` and drops `after=`,
    /// and `100%` is not even a valid encoding. The name therefore crosses the wire
    /// encoded, and the cursor - a record name the remote itself listed - as it
    /// came.
    #[test]
    fn a_branch_name_that_holds_a_query_character_crosses_the_wire_encoded() {
        assert_eq!(
            listing_path("http://host/project", Some("a&b"), Some("objects/aa/bb/cc")),
            "http://host/project/files?branch=a%26b&after=objects/aa/bb/cc",
            "a branch name was concatenated into the query"
        );
        assert_eq!(
            listing_path("http://host/project", Some("feat#x"), None),
            "http://host/project/files?branch=feat%23x&after=",
            "a branch name was sent as a fragment"
        );
        assert_eq!(
            listing_path("http://host/project", None, None),
            "http://host/project/files?after="
        );
    }

    /// The remote names where a page ends, so the transfer checks that the place
    /// actually moved: a page whose cursor does not go past the one it was asked
    /// with would ask for itself again, for ever.
    #[test]
    fn a_listing_cursor_that_does_not_move_is_refused() {
        let first = "objects/ab/cd/one".to_owned();
        assert_eq!(
            next_listing_cursor(None, Some(first.clone())).unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            next_listing_cursor(
                Some("objects/ab/cd/one"),
                Some("objects/ab/cd/two".to_owned())
            )
            .unwrap(),
            Some("objects/ab/cd/two".to_owned())
        );
        assert_eq!(
            next_listing_cursor(Some("objects/ab/cd/one"), None).unwrap(),
            None
        );

        let error = next_listing_cursor(Some("objects/ab/cd/one"), Some(first))
            .expect_err("a cursor that did not move was followed");
        assert!(format!("{error:#}").contains("not past"), "{error:#}");
        let error = next_listing_cursor(
            Some("objects/ab/cd/two"),
            Some("objects/ab/cd/one".to_owned()),
        )
        .expect_err("a cursor that moved backwards was followed");
        assert!(format!("{error:#}").contains("not past"), "{error:#}");
    }

    /// A peer that keeps answering "there is more" must not decide how long the
    /// transfer runs: the pages of one listing have a budget, and running out of it
    /// fails the transfer instead of ending it early.
    #[test]
    fn a_listing_that_does_not_end_runs_out_of_pages() {
        let mut pages = 0;
        for _ in 0..MAX_LISTING_PAGES {
            count_listing_page(&mut pages).unwrap();
        }
        let error = count_listing_page(&mut pages).expect_err("a listing that never ended");
        assert!(format!("{error:#}").contains("did not end"), "{error:#}");
    }

    /// A page names the names after the cursor it was asked with, so a name at or
    /// before that cursor is one the transfer has already passed - fetched, or
    /// found it has - and a page that lists such names again cannot make it fetch
    /// them a second time.
    #[test]
    fn a_name_the_transfer_has_passed_is_not_queued_again() {
        let mut pending = VecDeque::new();
        let mut seen = HashSet::new();
        extend_pending(
            &mut pending,
            &mut seen,
            [
                "objects/aa/one",
                "objects/bb/two",
                "objects/cc/three",
                "objects/cc/three",
            ],
            Some("objects/bb/two"),
        )
        .unwrap();
        assert_eq!(
            pending.iter().map(String::as_str).collect::<Vec<_>>(),
            ["objects/cc/three"],
            "a name the transfer had passed was queued, or a name of the page twice"
        );
    }
}
