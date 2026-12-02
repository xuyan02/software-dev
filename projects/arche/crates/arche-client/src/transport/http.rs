//! The HTTP transport: a request per step, answered by `arche serve`.

use std::fs;
use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use arche_core::pack::encode_bundle;
use arche_core::protocol::{BRANCH_NOT_FOUND, listing_cursor, validate_branch_name};
use arche_core::{CommitHash, Repository};

pub(crate) fn http_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let bundle = build_push_bundle(repo, force)?;
    let body = encode_bundle(&bundle);
    let base = url.trim_end_matches('/');
    let response = http_client()
        .post(format!("{base}/push"))
        .body(body)
        .send()?;
    if !response.status().is_success() {
        let status = response.status();
        // The body of a failed push is the other end's text, kept only for the message
        // below, and it is bounded like every other body read here: `Response::text`
        // runs to EOF, so the peer would decide how much this process holds, and an
        // allocation failure aborts after the push has already been sent. A body over
        // the bound, or one that is not text, costs its detail, not the diagnosis.
        let body = read_http_text(response, MAX_ERROR_BODY, "push").unwrap_or_default();
        return Err(push_failure(format!("push: HTTP {status}: "), body.trim()));
    }
    // The branch has landed, so what this workspace reads as the remote tip is now
    // this bundle's `new` - including when the comments below fail, which says nothing
    // about the branch ([`record_pushed_refs`]).
    record_pushed_refs(repo, &bundle)?;
    let comments = http_client()
        .put(format!("{base}/comments"))
        .body(repo.export_comments()?)
        .send()?;
    if !comments.status().is_success() {
        bail!("push comments: HTTP {}", comments.status());
    }
    // The server's answer assigns the ids; merging it keeps a comment added - and a
    // `resolve`/`clear` written - while the push was in flight, which the whole-table
    // replacement this used to be would have dropped from both sides.
    repo.import_comments(&read_http_body(comments, "push comments")?, true)?;
    Ok(())
}

/// The record listing of `branch` after `after`, or of every record when it is
/// `None`.
///
/// A listing names every record the remote can serve, so it is asked for one page
/// at a time: `after` is `None` for the first page and the cursor the previous page
/// named after that ([`arche_core::protocol::LISTING_PAGE_BYTES`]).
///
/// The `scoped` value says whether the listing that came back covered one branch.
/// A server that does not know `?branch=` answers `404` for the path - the same
/// status a `404` uses for "no such branch", which is why the two answers carry
/// different bodies - and the transfer falls back to the unscoped listing, with
/// every record the repository holds. Only that one case falls back: any other
/// failure is the server saying the listing could not be served, and treating it
/// as an older server would transfer the whole repository under it.
fn http_record_listing(
    client: &reqwest::blocking::Client,
    base: &str,
    branch: Option<&str>,
    after: Option<&str>,
) -> Result<RecordListing> {
    let Some(branch) = branch else {
        let response = client.get(listing_path(base, None, after)).send()?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: listing_cursor(&listing),
            listing,
            scoped: false,
        });
    };
    let response = client.get(listing_path(base, Some(branch), after)).send()?;
    if response.status().is_success() {
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: listing_cursor(&listing),
            listing,
            scoped: true,
        });
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        // The body is either the small answer about the branch or nothing at all,
        // so it is read within a limit of that size, not the record-body one.
        let body = read_http_body_at_most(response, MAX_SOURCE_BODY, "fetch files")?;
        if body == BRANCH_NOT_FOUND.as_bytes() {
            return Ok(RecordListing::MissingBranch);
        }
        // The server does not know `?branch=` at all: it answers the path as
        // unknown, without a body. Older than branch-scoped listing, and older
        // than paged listing as well - the whole listing is what it answers.
        let response = client.get(format!("{base}/files")).send()?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: None,
            listing,
            scoped: false,
        });
    }
    bail!("fetch files: HTTP {}", response.status())
}

/// The HTTP side of a transfer.
struct HttpTransport {
    url: String,
    base: String,
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    pub(crate) fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            base: url.trim_end_matches('/').to_owned(),
            client: http_client(),
        }
    }
}

impl Transport for HttpTransport {
    fn refs(&mut self) -> Result<Vec<(String, CommitHash)>> {
        remote_refs(&self.url)
    }

    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing> {
        http_record_listing(&self.client, &self.base, branch, after)
    }

    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let what = format!("fetch {relative}");
        let response = self
            .client
            .get(format!("{}/files/{relative}", self.base))
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!("{what}: HTTP {}", response.status());
        }
        Ok(Some(read_http_body(response, &what)?))
    }

    fn source(&mut self) -> Result<Option<String>> {
        http_source(&self.url)
    }

    fn comments(&mut self) -> Result<Option<Vec<u8>>> {
        let response = self.client.get(format!("{}/comments", self.base)).send()?;
        if response.status().is_success() {
            Ok(Some(read_http_body(response, "fetch comments")?))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            bail!("fetch comments: HTTP {}", response.status())
        }
    }
}

/// And the entry point every caller uses for an HTTP remote.
pub(crate) fn http_fetch(
    repo: &Repository,
    url: &str,
    branch: Option<&str>,
) -> Result<FetchTransfer> {
    let mut transport = HttpTransport::new(url);
    fetch_over(repo, branch, &mut transport)
}

fn http_source(url: &str) -> Result<Option<String>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/source")).send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("fetch source: HTTP {}", response.status());
    }
    let source = read_http_text(response, MAX_SOURCE_BODY, "fetch source")?
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    Ok((!source.is_empty()).then_some(source))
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

fn remote_refs(url: &str) -> Result<Vec<(String, CommitHash)>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/refs")).send()?;
    if !response.status().is_success() {
        bail!("fetch refs: HTTP {}", response.status());
    }
    let listing = read_http_text(response, MAX_LISTING_BODY, "fetch refs")?;
    listed_refs(listing.lines())
}

/// Parse the `name<TAB>hash` lines of a ref listing.
///
/// A ref listing is a listing like the record one: the lines come from the other
/// end, so one line may not be longer than [`MAX_LISTED_NAME`] and the listing as a
/// whole is bounded by the body it arrives in ([`MAX_LISTING_BODY`]).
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

fn http_client() -> reqwest::blocking::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = auth_token()
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

use crate::fetch::FetchTransfer;
use crate::fetch::fetch_over;
use crate::push::build_push_bundle;
use crate::push::push_failure;
use crate::push::record_pushed_refs;
use crate::transport::MAX_ERROR_BODY;
use crate::transport::MAX_LISTED_NAME;
use crate::transport::MAX_LISTING_BODY;
use crate::transport::MAX_RESPONSE_BODY;
use crate::transport::MAX_SOURCE_BODY;
use crate::transport::RecordListing;
use crate::transport::Transport;
use crate::transport::listing_path;

fn auth_token() -> Option<String> {
    if let Ok(token) = std::env::var("ARCHE_TOKEN") {
        return Some(token);
    }
    let mut paths = vec![PathBuf::from("/run/foundry/arche_token")];
    if let Ok(config) = std::env::var("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config).join("arche/token"));
    }
    if let Ok(home) = std::env::var("HOME") {
        paths.push(PathBuf::from(home).join(".config/arche/token"));
    }
    for path in paths {
        if let Ok(token) = fs::read_to_string(path) {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}
/// Read an HTTP response body, bounding what the response declares as well as
/// what it actually delivers.
///
/// `take` is what bounds a response whose declared length is missing or wrong:
/// the bytes that arrive are counted, and a body over the limit is refused
/// instead of being read into memory.
fn read_http_body(response: reqwest::blocking::Response, what: &str) -> Result<Vec<u8>> {
    read_http_body_at_most(response, MAX_RESPONSE_BODY, what)
}

/// Read an HTTP response body that may not exceed `limit` bytes.
fn read_http_body_at_most(
    response: reqwest::blocking::Response,
    limit: usize,
    what: &str,
) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length()
        && len > limit as u64
    {
        bail!("{what}: declared {len} bytes, more than {limit}");
    }
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("{what}: read response body"))?;
    if bytes.len() > limit {
        bail!("{what}: body is larger than {limit} bytes");
    }
    Ok(bytes)
}

/// Read an HTTP response body that is text - a listing, a source URL - within a
/// limit the caller picks for what it is.
fn read_http_text(
    response: reqwest::blocking::Response,
    limit: usize,
    what: &str,
) -> Result<String> {
    let bytes = read_http_body_at_most(response, limit, what)?;
    String::from_utf8(bytes).with_context(|| format!("{what}: body is not UTF-8"))
}
