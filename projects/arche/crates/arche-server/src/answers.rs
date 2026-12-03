//! What both transports answer: the ref listing, the record listing, one record.

use anyhow::{Context, Result, bail};
use arche_core::Repository;
use arche_core::protocol::{
    LISTING_PAGE_BYTES, decode_query_value, listing_page, valid_record_path, validate_branch_name,
};

/// The refs this repository names, one line per branch: `<branch>\t<hash>`.
///
/// The one implementation of the ref listing: HTTP answers it as the body, stdio adds
/// its `END` line to it.
pub(crate) fn ref_listing(repo: &Repository) -> Result<String> {
    // One read per ref, and a branch another client deletes while the listing is made
    // is a branch this listing does not have: see `Repository::branch_refs`.
    let mut body = String::new();
    for (branch, hash) in repo.branch_refs()? {
        body.push_str(&format!("{branch}\t{}\n", hash.to_hex()));
    }
    Ok(body)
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

/// One record's bytes, or `None` when this repository does not have that name.
///
/// The name comes from the other end, and it is the last place before it becomes a path
/// under `.arche`: checked here, once, for both transports.
pub(crate) fn record_answer(repo: &Repository, relative: &str) -> Result<Option<Vec<u8>>> {
    if !valid_record_path(relative) {
        bail!("invalid record path");
    }
    repo.record_bytes(relative)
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
