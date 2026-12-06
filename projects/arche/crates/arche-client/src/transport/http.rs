//! The HTTP transport: a request per step, answered by `arche serve`.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use arche_core::pack::encode_bundle;
use arche_core::protocol::{BRANCH_NOT_FOUND, listing_cursor};
use arche_core::{CommitHash, Repository};

use crate::fetch::FetchTransfer;
use crate::fetch::fetch_over;
use crate::push::build_push_bundle;
use crate::push::push_failure;
use crate::push::record_pushed_refs;
use crate::transport::Failure;
use crate::transport::MAX_ERROR_BODY;
use crate::transport::MAX_LISTING_BODY;
use crate::transport::MAX_RESPONSE_BODY;
use crate::transport::MAX_SOURCE_BODY;
use crate::transport::RecordListing;
use crate::transport::ServerBusy;
use crate::transport::Transport;
use crate::transport::listed_refs;
use crate::transport::listing_path;
use crate::transport::retry_while_busy;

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
    http_push_with(repo, url, force, HTTP_BOUNDS)
}

/// [`http_push`] with the waits a request is given named ([`HttpBounds`]).
///
/// The bound is a parameter so that the case which proves it is a bound - a peer that
/// accepts the connection and answers nothing - ends in seconds instead of waiting the
/// production value out ([`http_client_with`]); the command itself always passes
/// [`HTTP_BOUNDS`].
fn http_push_with(repo: &Repository, url: &str, force: bool, bounds: HttpBounds) -> Result<()> {
    let bundle = build_push_bundle(repo, force)?;
    let body = encode_bundle(&bundle);
    let base = url.trim_end_matches('/');
    // One client for the whole push: the bundle and the comment store are two
    // requests to the same host, and a client per request would hand shake twice.
    let client = http_client_with(url, bounds)?;
    let response = send_with_busy_retry(client.post(format!("{base}/push")).body(body), "push")?;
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
        client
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
    base: String,
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    /// The transport around one client for the whole transfer, built with the waits
    /// above (`bounds`, [`HTTP_BOUNDS`] for a command and a test's own for the case that
    /// pins them).
    fn new(url: &str, bounds: HttpBounds) -> Result<Self> {
        Ok(Self {
            base: url.trim_end_matches('/').to_owned(),
            // One client for the whole transfer: every listing page, record, ref,
            // source and comment read of a fetch is a request to the same host, and
            // the pool plus the credential decision made for it
            // ([`authorization_for`]) are what the whole transfer shares.
            client: http_client_with(url, bounds)?,
        })
    }
}

impl Transport for HttpTransport {
    fn refs(&mut self, failure: Failure) -> Result<Vec<(String, CommitHash)>> {
        remote_refs(&self.client, &self.base, failure)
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
        http_source(&self.client, &self.base)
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
    http_fetch_with(repo, url, branch, HTTP_BOUNDS)
}

/// [`http_fetch`] with the waits a request is given named ([`HttpBounds`]), as
/// [`http_push_with`] has them.
fn http_fetch_with(
    repo: &Repository,
    url: &str,
    branch: Option<&str>,
    bounds: HttpBounds,
) -> Result<FetchTransfer> {
    let mut transport = HttpTransport::new(url, bounds)?;
    fetch_over(repo, branch, &mut transport)
}

/// The source URL the remote records, asked with the transfer's own client: the
/// request is to the same host as the rest of the fetch, and a client of its own
/// would hand shake again and decide the credential again for one request.
fn http_source(client: &reqwest::blocking::Client, base: &str) -> Result<Option<String>> {
    let response = send_with_busy_retry(client.get(format!("{base}/source")), "fetch source")?;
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
///
/// `client` and `base` are the transfer's own ([`HttpTransport`]), so this read uses
/// the connection pool and the credential decision of the rest of the fetch instead of
/// building a client for one request.
fn remote_refs(
    client: &reqwest::blocking::Client,
    base: &str,
    failure: Failure,
) -> Result<Vec<(String, CommitHash)>> {
    let response = client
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

/// How long building a connection to the remote may take before the request is given up.
///
/// Without it a host that does not answer - a blackholed address, a SYN dropped in the
/// middle - is left to the kernel's TCP retransmission timeout, and this command waits for
/// as long as the network decides. The value is the one the ssh transport gives `ssh`'s
/// `ConnectTimeout` (`SSH_CONNECT_TIMEOUT_SECS`), so both transports give up on an
/// unreachable host at the same point.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one request may take, from the connect to the last byte of the answer.
///
/// `reqwest`'s blocking client has no read timeout of its own, and a request without one
/// is a wait whose length the other end decides: a server that accepts the connection and
/// then says nothing - `arche serve` stuck on the repository lock or a hung mount, a proxy
/// that keeps the connection open and forwards nothing, a half-open connection a NAT left
/// behind - keeps `arche fetch` / `arche push` waiting until something else ends it, or
/// forever when the command runs by hand.
///
/// The value has to be read against the largest thing the two sides exchange, one whole
/// push bundle: [`MAX_RESPONSE_BODY`], the same 128 MiB bound the server puts on a request
/// body (`MAX_REQUEST_BODY`). A request at the top of that range over a link that still
/// works has to fit, so this is not a "small answer" value - four minutes is ~4.5 Mbit/s
/// for the whole bundle, slow but working; below that the peer has stopped moving bytes
/// rather than merely being slow. It also has to fit under `agentd`'s fallback of five
/// minutes without output, the same bound the ssh transport's session watchdog picks
/// (`SSH_SESSION_STALL_TIMEOUT`): the client ending with a sentence that names the timeout
/// is what an agent can act on, while being killed by the fallback leaves nothing to read.
/// `progress.rs`'s 30-second heartbeat keeps the fallback away from a transfer that is
/// working, and a peer that stopped answering writes nothing at all.
const HTTP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(240);

/// The two waits one HTTP request gets: a connection ([`HTTP_CONNECT_TIMEOUT`]) and the
/// whole answer ([`HTTP_RESPONSE_TIMEOUT`]).
///
/// Named as a pair so that the production values are decided in one place, and so that
/// [`http_fetch_with`] / [`http_push_with`] can be handed a pair of a test's own: the case
/// that pins the bound must end in seconds, and it must do that without lowering the bound
/// a real deployment gets.
#[derive(Clone, Copy)]
struct HttpBounds {
    connect: Duration,
    response: Duration,
}

/// The waits every request this client makes gets ([`HttpBounds`]).
const HTTP_BOUNDS: HttpBounds = HttpBounds {
    connect: HTTP_CONNECT_TIMEOUT,
    response: HTTP_RESPONSE_TIMEOUT,
};

/// The client every request to `url` is made with, and the one place the
/// `Authorization` header is decided ([`authorization_for`]).
///
/// It waits at most `bounds` for a connection and for the answer ([`HttpBounds`];
/// [`HTTP_BOUNDS`] is what a command passes, a shorter pair is what the case that pins
/// the bound passes).
///
/// A client that cannot be built is an error and not a client without the header:
/// the fallback this used to be dropped the token silently, and every request of
/// the command then answered `401` with nothing saying the credential never left
/// this process. The credential itself is read by [`bearer_token`], which applies
/// the same rule to a token that could not be read.
fn http_client_with(url: &str, bounds: HttpBounds) -> Result<reqwest::blocking::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = bearer_token()? {
        let token_host = token.host.as_deref();
        if let Some(authorization) = authorization_for(url, Some(token.value.as_str()), token_host)?
        {
            let value = reqwest::header::HeaderValue::from_str(&authorization)
                .with_context(|| format!("http: the token sent to {url} is not a header value"))?;
            headers.insert(reqwest::header::AUTHORIZATION, value);
        } else if token_host.is_none() {
            warn_of_unscoped_token(url);
        }
    }
    reqwest::blocking::Client::builder()
        .connect_timeout(bounds.connect)
        .timeout(bounds.response)
        .default_headers(headers)
        .build()
        .with_context(|| format!("http: build the client for {url}"))
}

/// Say once that a token is configured but is not being sent, because the deployment
/// that wrote it did not name the host it belongs to.
///
/// Without [`TOKEN_HOST_ENV`] this client cannot tell which host the token belongs to,
/// and the URL it is asked to talk to comes from the command line and from the
/// workspace's `remote=`, so the URL must not be what decides where the credential
/// goes. The token is therefore sent nowhere - and that has to be visible, because the
/// `401` it leads to is otherwise indistinguishable from a wrong token. It is a
/// message and not an error so that a deployment which only wrote the token keeps
/// working and can add the host when it is ready.
fn warn_of_unscoped_token(url: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "arche: the configured token is not sent to {url}: {TOKEN_HOST_ENV} is not set, so \
             this client cannot tell which host the token belongs to; set \
             {TOKEN_HOST_ENV}=host or host:port to send it to the host it was issued for"
        );
    });
}

/// The host the bearer token belongs to, as the deployment that installs the token
/// sets it ([`TOKEN_HOST_ENV`]).
const TOKEN_HOST_ENV: &str = "ARCHE_TOKEN_HOST";

/// The bearer token this command may send.
struct BearerToken {
    /// The credential itself, the value `Authorization: Bearer <value>` carries.
    value: String,
    /// The host, and the port when it has one, this token belongs to; `None` when the
    /// deployment did not name one, and then the token is not sent anywhere
    /// ([`authorization_for`], and the message [`warn_of_unscoped_token`] writes).
    host: Option<String>,
}

/// The token this command may send, with the host it may be sent to.
///
/// The host is a separate setting ([`TOKEN_HOST_ENV`]) and not the URL being asked:
/// the URL comes from the command line and from the workspace's `remote=`, so a
/// mistyped or rewritten remote would be choosing the host the credential is sent
/// to. The token is the control plane's admin credential over HTTP (design.md
/// §14.4), so the deployment that writes it names the host next to it.
///
/// A token whose host is not named is not an error and not a credential that is
/// quietly sent somewhere: it is a token this client does not send, and the command
/// says once why ([`warn_of_unscoped_token`]).
fn bearer_token() -> Result<Option<BearerToken>> {
    let Some(value) = auth_token()? else {
        return Ok(None);
    };
    Ok(Some(BearerToken {
        value,
        host: token_host_setting()?,
    }))
}

/// The host the token belongs to, as this process was told it ([`TOKEN_HOST_ENV`]);
/// `None` when the setting is absent or names nothing.
///
/// A value that is not text is an error: it is a setting that was meant to take
/// effect, and reading it as "no host" would leave the token unsent for a reason
/// nobody can see.
fn token_host_setting() -> Result<Option<String>> {
    let Some(value) = std::env::var_os(TOKEN_HOST_ENV) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| anyhow::anyhow!("{TOKEN_HOST_ENV} is not text"))?;
    let value = value.trim();
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

/// Whether `url` is a request the token configured for `token_host` may be attached
/// to, and the header value when it is.
///
/// The token goes to the one host it was issued for and to no other: the URL comes
/// from the command line and from the workspace's `remote=`, so it is the configured
/// host ([`TOKEN_HOST_ENV`]) that decides where the credential may travel, not the
/// address a mistyped or rewritten remote happens to name. A request to any other
/// host - including a name that merely starts with the configured one - carries no
/// header, which is the right answer for a remote that is not the token's own.
///
/// The scheme is deliberately not part of the rule: `help/remote.md` documents
/// `arche remote add http://host:7700/<repo>` with `arche serve --token`, so a
/// deployment that names a host has also decided how that host is reached, and
/// refusing `http` here would turn the documented setup into a `401` that says
/// nothing about a credential held back locally. What is not negotiable is the host.
///
/// A token with no configured host belongs to nothing this client can name and is
/// not sent, which the command reports once ([`warn_of_unscoped_token`]). A
/// configured host that cannot be read - a URL, a user, whitespace, a port that is
/// not a number - is an error: a policy that was meant to take effect must not
/// silently apply to nothing.
fn authorization_for(
    url: &str,
    token: Option<&str>,
    token_host: Option<&str>,
) -> Result<Option<String>> {
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return Ok(None);
    };
    // A host that names nothing is the same as no host at all
    // ([`token_host_setting`] trims the setting it reads).
    let Some(token_host) = token_host.map(str::trim).filter(|host| !host.is_empty()) else {
        return Ok(None);
    };
    let (host, port) = split_host_port(token_host)
        .with_context(|| format!("{TOKEN_HOST_ENV}={token_host:?} is not a host or host:port"))?;
    let url = reqwest::Url::parse(url).with_context(|| format!("http: {url:?} is not a URL"))?;
    let Some(url_host) = host_of_url(&url) else {
        return Ok(None);
    };
    if !url_host.eq_ignore_ascii_case(host) {
        return Ok(None);
    }
    if let Some(port) = port
        && Some(port) != url.port_or_known_default()
    {
        return Ok(None);
    }
    Ok(Some(format!("Bearer {token}")))
}

/// The host `url` names, without the brackets an IPv6 address carries there.
///
/// `Url::host_str` writes an IPv6 address as `[::1]`, while a configured host is
/// written - and read by [`split_host_port`] - as `::1`. Comparing those two forms
/// as they are would never match, so a token configured for an IPv6 host would be
/// attached to nothing.
fn host_of_url(url: &reqwest::Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match host.strip_prefix('[') {
        Some(host) => host.strip_suffix(']')?.to_owned(),
        None => host.to_owned(),
    })
}

/// The host and optional port a configured token host names: `host`, `host:port`, or
/// a bracketed IPv6 address with or without a port.
///
/// Anything that is not just that - a path, a user, whitespace - is `None`, and
/// [`authorization_for`] reports it as the error it is: a value this does not
/// understand must not be read as "the host part of something longer".
fn split_host_port(configured: &str) -> Option<(&str, Option<u16>)> {
    if configured.is_empty()
        || configured
            .bytes()
            .any(|byte| matches!(byte, b'/' | b'@' | b'?' | b'#' | b' ' | b'\t'))
    {
        return None;
    }
    if let Some(rest) = configured.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        let port = match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':')?.parse().ok()?),
        };
        return (!host.is_empty()).then_some((host, port));
    }
    match configured.rsplit_once(':') {
        Some((host, port)) => {
            if host.is_empty() || host.contains(':') {
                return None;
            }
            Some((host, Some(port.parse().ok()?)))
        }
        None => Some((configured, None)),
    }
}

/// The token this command was given, from the environment or from the first of the
/// files that has one.
///
/// A token that is there but cannot be read is an error that names the file and the
/// reason - the token used to be read with `if let Ok(...)`, so a file that existed
/// and could not be read became a command that ran without credentials, and the
/// caller saw a `401` about a server it could not tell apart from a wrong token. It
/// is reported only when no other source has the token
/// ([`token_from_files`]): the system path belongs to the deployment and a command
/// run by another account may not be able to read it, and that must not take away
/// the token in the user's own configuration directory.
fn auth_token() -> Result<Option<String>> {
    if let Some(value) = token_from_env(std::env::var_os("ARCHE_TOKEN"))? {
        return Ok(Some(value));
    }
    let mut paths = vec![PathBuf::from("/run/foundry/arche_token")];
    if let Ok(config) = std::env::var("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config).join("arche/token"));
    }
    if let Ok(home) = std::env::var("HOME") {
        paths.push(PathBuf::from(home).join(".config/arche/token"));
    }
    token_from_files(&paths)
}

/// The token `ARCHE_TOKEN` holds, if the variable is set.
///
/// A value that is not text, or that is empty, is an error rather than "not
/// configured": it is a credential someone meant this command to use, and ignoring
/// it leaves every `401` afterwards looking like a wrong token.
fn token_from_env(value: Option<std::ffi::OsString>) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(value) = value.to_str() else {
        bail!("ARCHE_TOKEN is not text: a configured token is not one this client may ignore");
    };
    let value = value.trim();
    if value.is_empty() {
        bail!("ARCHE_TOKEN is empty: a configured token is not one this client may ignore");
    }
    Ok(Some(value.to_owned()))
}

/// The first token among `paths`, in order.
///
/// A candidate that cannot be read, or that exists and holds nothing, is remembered
/// and the search goes on: those are candidates without a token in them, not one
/// that vetoes the sources after it (an unreadable `/run/foundry/arche_token` is
/// normal for a command run by another account). Only when no candidate gives a
/// token is the first of those failures reported, with its path and reason.
fn token_from_files(paths: &[PathBuf]) -> Result<Option<String>> {
    let mut failure: Option<String> = None;
    for path in paths {
        match fs::read_to_string(path) {
            Ok(token) => {
                let token = token.trim();
                if token.is_empty() {
                    failure.get_or_insert_with(|| {
                        format!(
                            "{} is empty: a configured token is not one this client may ignore",
                            path.display()
                        )
                    });
                    continue;
                }
                return Ok(Some(token.to_owned()));
            }
            // A file that is not there is simply not a source of the token.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                failure.get_or_insert_with(|| {
                    format!(
                        "{} cannot be read ({error}): the token was not sent",
                        path.display()
                    )
                });
            }
        }
    }
    match failure {
        Some(failure) => bail!(failure),
        None => Ok(None),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The credential is the control plane's admin token (§14.4), so the request it
    /// is attached to has to be the one host the token belongs to - and to no other,
    /// whichever address a mistyped or rewritten `remote=` names.
    #[test]
    fn the_token_goes_to_its_own_host_only() {
        for url in [
            "https://arche.example.test/repo",
            // `help/remote.md` documents `arche remote add http://host:7700/<repo>`
            // with `arche serve --token`: a deployment that names its host has also
            // decided how that host is reached, so the clear scheme is not what
            // decides whether the credential may be used.
            "http://arche.example.test/repo",
            // The default port of the scheme it is reached on.
            "https://ARCHE.EXAMPLE.TEST:443/repo",
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), Some("arche.example.test"))
                    .expect("a host was not read"),
                Some("Bearer t".to_owned()),
                "the token was not sent to the host it belongs to: {url}"
            );
        }
        for url in [
            // Another host, whether the URL was typed or a workspace `remote=` was
            // rewritten to it.
            "https://any-host.example/repo",
            "http://any-host.example/repo",
            // A host name that merely starts with the configured one.
            "https://arche.example.test.example/repo",
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), Some("arche.example.test"))
                    .expect("a host was not read"),
                None,
                "{url} was sent the token"
            );
        }
        assert_eq!(
            authorization_for(
                "https://arche.example.test/repo",
                None,
                Some("arche.example.test")
            )
            .expect("a host was not read"),
            None,
            "a request with no token carried one"
        );
    }

    /// A configured host may name the port, and then only that port is the host the
    /// token belongs to. A configured value that is not a host is an error, not a
    /// value that silently attaches the token to nothing.
    #[test]
    fn a_configured_host_may_name_a_port() {
        assert_eq!(
            authorization_for(
                "https://arche.example.test:8443/repo",
                Some("t"),
                Some("arche.example.test:8443")
            )
            .expect("a host was not read"),
            Some("Bearer t".to_owned()),
            "a matching port did not carry the token"
        );
        for url in [
            "https://arche.example.test/repo",
            "https://arche.example.test:9443/repo",
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), Some("arche.example.test:8443"))
                    .expect("a host was not read"),
                None,
                "{url} was sent a token configured for another port"
            );
        }
        for configured in [
            "https://arche.example.test",
            "user@arche.example.test",
            "arche.example.test/repos",
            "arche.example.test:not-a-port",
        ] {
            let error = authorization_for(
                "https://arche.example.test/repo",
                Some("t"),
                Some(configured),
            )
            .expect_err(&format!("{configured} was read as a host"));
            let message = format!("{error:#}");
            assert!(message.contains(TOKEN_HOST_ENV), "{message}");
            assert!(message.contains(configured), "{message}");
        }
    }

    /// A URL writes an IPv6 host in brackets and a configured host is written without
    /// them; the two name the same host, so the comparison has to see that.
    #[test]
    fn an_ipv6_host_matches_however_it_is_written() {
        for (url, configured) in [
            ("https://[::1]/repo", "[::1]"),
            ("https://[::1]:8443/repo", "[::1]:8443"),
            ("http://[2001:db8::1]/repo", "[2001:db8::1]"),
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), Some(configured)).expect("a host was not read"),
                Some("Bearer t".to_owned()),
                "{url} with {configured} did not carry the token"
            );
        }
        for (url, configured) in [
            ("https://[::2]/repo", "[::1]"),
            ("https://[::1]:9443/repo", "[::1]:8443"),
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), Some(configured)).expect("a host was not read"),
                None,
                "{url} was sent a token configured for {configured}"
            );
        }
    }

    /// A token whose host the deployment did not name is attached to nothing: the URL
    /// must not be what chooses, and the command says once why
    /// ([`warn_of_unscoped_token`]) instead of failing a deployment that only wrote
    /// the token.
    #[test]
    fn a_token_with_no_host_is_sent_to_nothing() {
        for host in [None, Some(""), Some("   ")] {
            assert_eq!(
                authorization_for("https://arche.example.test/repo", Some("t"), host)
                    .expect("a missing host is not an error"),
                None,
                "a token with no host was sent"
            );
        }
    }

    /// A token that is there but is not text, or is empty, is a configured credential
    /// this client would otherwise ignore - and every `401` after that looks like a
    /// wrong token.
    #[test]
    fn a_token_that_is_not_text_is_named() {
        #[cfg(unix)]
        {
            use std::ffi::OsString;
            use std::os::unix::ffi::OsStringExt;
            let value = OsString::from_vec(b"t\xff".to_vec());
            let error = token_from_env(Some(value)).expect_err("a token that is not text was read");
            assert!(format!("{error:#}").contains("ARCHE_TOKEN"), "{error:#}");
        }
        let error = token_from_env(Some("   ".into())).expect_err("an empty token was accepted");
        assert!(format!("{error:#}").contains("ARCHE_TOKEN"), "{error:#}");
        assert_eq!(
            token_from_env(None).expect("an absent token is not an error"),
            None
        );
        assert_eq!(
            token_from_env(Some(" t ".into())).expect("a token was not read"),
            Some("t".to_owned())
        );
    }

    /// A token file that exists and cannot be read is named in the error, with the
    /// reason: it used to be the same as a token that was never configured.
    #[test]
    fn a_token_file_that_cannot_be_read_is_named() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let error = token_from_files(std::slice::from_ref(&path))
            .expect_err("a directory was read as a token");
        let message = format!("{error:#}");
        assert!(
            message.contains(&path.display().to_string()),
            "the path that could not be read was not named: {message}"
        );
        assert!(message.contains("cannot be read"), "{message}");

        let mut empty = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        empty.write_all(b"\n\n").unwrap();
        let error = token_from_files(&[empty.path().to_path_buf()])
            .expect_err("an empty token was accepted");
        assert!(
            format!("{error:#}").contains("is empty"),
            "an empty token file was not reported: {error:#}"
        );

        // A file that is not there is not a token source, and there is an answer
        // even when none of them is.
        let missing = directory.path().join("no-such-token");
        assert!(
            token_from_files(&[missing])
                .expect("a missing token file was an error")
                .is_none()
        );
    }

    /// A candidate without a token in it - unreadable, or empty - is remembered and
    /// the search goes on: it must not veto the source after it, and it must still be
    /// reported when it is the only thing there.
    #[test]
    fn a_candidate_without_a_token_does_not_veto_the_next_one() {
        let directory = tempfile::tempdir().unwrap();
        // A directory is not readable as a token file.
        let unreadable = directory.path().to_path_buf();
        let mut empty = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        empty.write_all(b"\n").unwrap();
        let mut own = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        own.write_all(b" user-token \n").unwrap();
        let paths = [
            unreadable.clone(),
            empty.path().to_path_buf(),
            own.path().to_path_buf(),
        ];
        assert_eq!(
            token_from_files(&paths).expect("a token was reported as an error"),
            Some("user-token".to_owned()),
            "a candidate without a token hid the token that came after it"
        );
        // With no later source, the first failure is what the command reports.
        let error = token_from_files(&paths[..2]).expect_err("no token was reported");
        let message = format!("{error:#}");
        assert!(
            message.contains(&unreadable.display().to_string()),
            "{message}"
        );
        assert!(message.contains("cannot be read"), "{message}");
    }

    /// A peer that accepts the connection and then says nothing is the wait this
    /// transport used to leave to the other end of it: both directions of a transfer
    /// have to end within their bound, with an error that names the timeout.
    ///
    /// The bounds are the test's own ([`HttpBounds`]), short enough that the case is
    /// over in seconds. What it pins is that a request is bounded at all and that the
    /// bound is the one this client builds into the request; that the production values
    /// are [`HTTP_RESPONSE_TIMEOUT`] this many seconds is the constants above, not
    /// something a test can afford to wait for.
    #[test]
    fn a_peer_that_accepts_and_says_nothing_ends_the_fetch_and_the_push() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local listener");
        let address = listener.local_addr().expect("the listener's address");
        // Accept and hold: the TCP handshake succeeds and no byte of an answer follows,
        // which is what a server that stopped moving bytes looks like from here. The
        // thread ends with the process, and the connections it holds with it.
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => held.push(stream),
                    Err(_) => break,
                }
            }
        });

        let directory = tempfile::tempdir().expect("a temporary directory");
        let repo = Repository::init(directory.path()).expect("init the repository");
        let url = format!("http://{address}");
        let bounds = HttpBounds {
            connect: Duration::from_secs(1),
            response: Duration::from_secs(1),
        };

        let started = std::time::Instant::now();
        let fetched = http_fetch_with(&repo, &url, None, bounds);
        let pushed = http_push_with(&repo, &url, false, bounds);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "the two requests took {elapsed:?}, more than the bound they were given"
        );

        let error = match fetched {
            Ok(_) => panic!("a fetch against a peer that answers nothing returned a transfer"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(
            message.contains("timed out"),
            "the fetch error does not name the timeout: {message}"
        );

        let error = pushed.expect_err("a push against a peer that answers nothing succeeded");
        let message = format!("{error:#}");
        assert!(
            message.contains("timed out"),
            "the push error does not name the timeout: {message}"
        );
    }
}
