//! The HTTP transport: a request per step, answered by `arche serve`.

use std::fs;
use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use arche_core::pack::encode_bundle;
use arche_core::protocol::{BRANCH_NOT_FOUND, listing_cursor, validate_branch_name};
use arche_core::{CommitHash, Repository};

/// Send one request, trying it again while the server answers that it is busy.
///
/// `what` names the request in the errors, the way every message of this file does. The
/// request is cloned before each send ([`reqwest::blocking::RequestBuilder::try_clone`]),
/// because a `503` may be the answer to a request the server never read: the bytes have to
/// still be here to send them again. Every body sent from this file is a byte vector, which
/// the clone shares instead of copying; a request whose body cannot be made again is sent
/// once, and its `503` is returned as it came so that the caller reports it like any other
/// failed status.
///
/// How often a busy answer is tried again, and how long the wait between two attempts is,
/// belongs to the transport layer ([`retry_while_busy`]) and not to this file: the same
/// policy is what `crate::fetch` uses for the ref read it makes under a local lock, so the
/// two cannot drift apart.
fn send_with_busy_retry(
    request: reqwest::blocking::RequestBuilder,
    what: &str,
) -> Result<reqwest::blocking::Response> {
    // The request of the attempt about to be sent: the first one, and after a busy answer
    // the clone that was taken before the send which was not served.
    let mut next = Some(request);
    retry_while_busy(|| {
        let request = next
            .take()
            .expect("every attempt that is made has the request to send");
        // Taken before the send: what came back may say that this request was never
        // served, and the clone is then what sends it again.
        let retry = request.try_clone();
        let response = request
            .send()
            .with_context(|| format!("{what}: send the request"))?;
        if response.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(response);
        }
        // A body that cannot be made again is a request this cannot send a second time;
        // every body sent from this file is bytes, so what is left here is the caller
        // reporting the `503` it was given.
        let Some(retry) = retry else {
            return Ok(response);
        };
        next = Some(retry);
        // The answer is read here, and the server closes its connection with it: what this
        // client must not do is keep one while it waits for the next attempt.
        Err(busy_answer(response, what))
    })
}

/// The busy answer of one attempt, with the server's own text in it.
///
/// The text is the only thing that says which of the server's three capacity states this
/// was, so it is read here - within [`MAX_ERROR_BODY`], because it is the peer's body like
/// any other - and kept for the error [`retry_while_busy`] builds when the attempts are
/// spent. Reading it is a wait the peer decides, so this is only reached where no lock of
/// this workspace is held ([`Failure::Explained`]): a `503` answered to a request made under
/// the ref lock is reported as busy without its body, and the retry reads the sentence.
fn busy_answer(response: reqwest::blocking::Response, what: &str) -> anyhow::Error {
    ServerBusy::new(
        what,
        read_http_text(response, MAX_ERROR_BODY, what)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    )
    .into()
}

pub(crate) fn http_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let bundle = build_push_bundle(repo, force)?;
    let body = encode_bundle(&bundle);
    let base = url.trim_end_matches('/');
    let response = send_with_busy_retry(
        http_client().post(format!("{base}/push")).body(body),
        "push",
    )?;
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
    let comments = send_with_busy_retry(
        http_client()
            .put(format!("{base}/comments"))
            .body(repo.export_comments()?),
        "push comments",
    )?;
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
        let response =
            send_with_busy_retry(client.get(listing_path(base, None, after)), "fetch files")?;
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
    let response = send_with_busy_retry(
        client.get(listing_path(base, Some(branch), after)),
        "fetch files",
    )?;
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
        // unknown, without a body. Older than branch-scoped listing - and possibly
        // older than paged listing as well, which is why the answer is read the same
        // way as any other page: a `MORE` marker means this server does page its
        // listing, and the walk follows the cursor it names, rather than taking the
        // first page for the whole listing. An answer with no marker is the whole
        // listing, which is what the oldest server gives.
        let response =
            send_with_busy_retry(client.get(listing_path(base, None, after)), "fetch files")?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: listing_cursor(&listing),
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
    fn refs(&mut self, failure: Failure) -> Result<Vec<(String, CommitHash)>> {
        remote_refs(&self.url, failure)
    }

    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing> {
        http_record_listing(&self.client, &self.base, branch, after)
    }

    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let what = format!("fetch {relative}");
        let response = send_with_busy_retry(
            self.client.get(format!("{}/files/{relative}", self.base)),
            &what,
        )?;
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
        let response = send_with_busy_retry(
            self.client.get(format!("{}/comments", self.base)),
            "fetch comments",
        )?;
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
    let response =
        send_with_busy_retry(http_client().get(format!("{base}/source")), "fetch source")?;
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

/// The refs of the remote, asked once.
///
/// It is one request and no wait of its own: a busy server is reported as [`ServerBusy`] and
/// the caller waits for it with the lock released ([`retry_while_busy`]), because the refs
/// are read under the lock that also writes them (`Repository::lock_remote_refs`) and a wait
/// the remote decides must not be spent inside it.
///
/// `failure` is the other half of that rule, and it is the caller's answer rather than this
/// function's: the sentence a failed answer carries is read only where no lock is held. The
/// first ref listing of a transfer is that place - it is what a misspelt remote or a
/// directory that is not a repository is reported from, and there is nothing of this
/// workspace held while it is asked - so that read asks for
/// [`Failure::Explained`]; the listing the transfer re-reads to point its refs is made under
/// the lock and takes the status alone.
fn remote_refs(url: &str, failure: Failure) -> Result<Vec<(String, CommitHash)>> {
    let base = url.trim_end_matches('/');
    let response = http_client()
        .get(format!("{base}/refs"))
        .send()
        .context("fetch refs: send the request")?;
    if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        // A busy answer's body is the same kind of wait as any other failed answer's: the
        // peer sends its status and may then stop, and this read is made under the ref
        // lock whenever `failure` says the sentence may not be read (see `Failure`). The
        // retry `retry_while_busy` takes happens outside the lock and asks again, which is
        // where the sentence is read; the error the spent attempts build still says the
        // server was busy and to run the command again, which is all the answer was for.
        return Err(match failure {
            Failure::Status => ServerBusy::new("fetch refs", String::new()).into(),
            Failure::Explained => busy_answer(response, "fetch refs"),
        });
    }
    if !response.status().is_success() {
        // The body of a failure is the other end's sentence about it, and the refs are the
        // first request of a clone or a fetch: a name that names no repository is said there
        // in words ("... is not an Arche repository", or the unfinished initialisation the
        // client should run again), so dropping it would leave a misspelt remote reported as
        // a status number with nothing to act on. An answer without a body is still one, and
        // an answer this read may not wait for is the status alone ([`Failure`]).
        bail!("fetch refs: {}", refs_failure(response, failure));
    }
    let listing = read_http_text(response, MAX_LISTING_BODY, "fetch refs")?;
    listed_refs(listing.lines())
}

/// What a failed ref listing is reported as: its status, and the remote's sentence when
/// this read may spend the wait that reading it takes.
fn refs_failure(response: reqwest::blocking::Response, failure: Failure) -> String {
    let status = response.status();
    let reason = match failure {
        Failure::Status => return format!("HTTP {status}"),
        Failure::Explained => {
            read_http_text(response, MAX_ERROR_BODY, "fetch refs").unwrap_or_default()
        }
    };
    let reason = reason.trim();
    if reason.is_empty() {
        return format!("HTTP {status}");
    }
    format!("HTTP {status}: {reason}")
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
use crate::transport::Failure;
use crate::transport::MAX_ERROR_BODY;
use crate::transport::MAX_LISTED_NAME;
use crate::transport::MAX_LISTING_BODY;
use crate::transport::MAX_RESPONSE_BODY;
use crate::transport::MAX_SOURCE_BODY;
use crate::transport::RecordListing;
use crate::transport::ServerBusy;
use crate::transport::Transport;
use crate::transport::listing_path;
use crate::transport::retry_while_busy;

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
