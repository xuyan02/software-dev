//! The HTTP transport: a request per step, answered by `arche serve`.

use std::fs;
use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use arche_core::pack::encode_bundle;
use arche_core::protocol::{BRANCH_NOT_FOUND, listing_cursor};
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
    // One client for the whole push: the bundle and the comment store are two
    // requests to the same host, and a client per request would hand shake twice.
    let client = http_client(url)?;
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
    url: String,
    base: String,
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    pub(crate) fn new(url: &str) -> Result<Self> {
        Ok(Self {
            url: url.to_owned(),
            base: url.trim_end_matches('/').to_owned(),
            // One client for the whole transfer: every listing page, record and
            // ref read of a fetch is a request to the same host, and the pool
            // this client holds is what keeps them on one connection.
            client: http_client(url)?,
        })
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
    let mut transport = HttpTransport::new(url)?;
    fetch_over(repo, branch, &mut transport)
}

fn http_source(url: &str) -> Result<Option<String>> {
    let base = url.trim_end_matches('/');
    let response = send_with_busy_retry(
        http_client(url)?.get(format!("{base}/source")),
        "fetch source",
    )?;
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
fn remote_refs(url: &str, failure: Failure) -> Result<Vec<(String, CommitHash)>> {
    let base = url.trim_end_matches('/');
    let response = http_client(url)?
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

/// The client every request to `url` is made with, and the one place the
/// `Authorization` header is decided ([`authorization_for`]).
///
/// A client that cannot be built is an error and not a client without the header:
/// the fallback this used to be dropped the token silently, and every request of
/// the command then answered `401` with nothing saying the credential never left
/// this process. The credential itself is read by [`bearer_token`], which applies
/// the same rule to a token that could not be read.
fn http_client(url: &str) -> Result<reqwest::blocking::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = bearer_token()?
        && let Some(authorization) = authorization_for(url, Some(token.value.as_str()), &token.host)
    {
        let value = reqwest::header::HeaderValue::from_str(&authorization).with_context(|| {
            format!(
                "http: the token configured for {} is not a header value",
                token.host
            )
        })?;
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .build()
        .with_context(|| format!("http: build the client for {url}"))
}

/// The host the bearer token belongs to, as the deployment that installs the token
/// sets it ([`TOKEN_HOST_ENV`]).
const TOKEN_HOST_ENV: &str = "ARCHE_TOKEN_HOST";

/// The bearer token and the host it may be sent to.
struct BearerToken {
    /// The credential itself, the value `Authorization: Bearer <value>` carries.
    value: String,
    /// The host, and the port when it has one, this token belongs to.
    host: String,
}

/// The token this command may send, with the host it may send it to.
///
/// The host is a separate setting ([`TOKEN_HOST_ENV`]) and not the URL being asked:
/// the URL comes from the command line and from the workspace's `remote=`, so a
/// mistyped or rewritten remote would be choosing the host the credential is sent
/// to. The token is the control plane's admin credential over HTTP (design.md
/// §14.4), so the deployment that writes it names the host next to it. A token with
/// no host is an error rather than a token that is quietly never sent: a configured
/// policy that does not apply must not look as if it did.
fn bearer_token() -> Result<Option<BearerToken>> {
    let Some(value) = auth_token()? else {
        return Ok(None);
    };
    let host = std::env::var(TOKEN_HOST_ENV).ok();
    bearer_token_from(value, host.as_deref())
}

/// [`bearer_token`] with the two settings given, so that the rule can be tested
/// without the process environment.
fn bearer_token_from(value: String, host: Option<&str>) -> Result<Option<BearerToken>> {
    let host = host.map(str::trim).filter(|host| !host.is_empty());
    let Some(host) = host else {
        bail!(
            "the Arche token is configured but {TOKEN_HOST_ENV} is not: set it to the host the \
             token belongs to (host or host:port), so that the token is only sent there"
        );
    };
    Ok(Some(BearerToken {
        value,
        host: host.to_owned(),
    }))
}

/// Whether `url` is a request the token configured for `token_host` may be attached
/// to, and the header value when it is.
///
/// The rule is the narrowest one that still works: the token only travels over
/// `https`, where TLS authenticates the host name, and only to the host (and port,
/// when the configured host names one) the token belongs to. Everything else is a
/// request without the header - a plain `http` URL, another host, a host name the
/// configured value does not match - because the alternative is handing the admin
/// credential to whatever a URL happens to name.
fn authorization_for(url: &str, token: Option<&str>, token_host: &str) -> Option<String> {
    let token = token?;
    if token.is_empty() {
        return None;
    }
    let (host, port) = split_host_port(token_host)?;
    let url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    if !url.host_str()?.eq_ignore_ascii_case(host) {
        return None;
    }
    if let Some(port) = port
        && Some(port) != url.port_or_known_default()
    {
        return None;
    }
    Some(format!("Bearer {token}"))
}

/// The host and optional port a configured token host names: `host`, `host:port`, or
/// a bracketed IPv6 address with or without a port.
///
/// Anything that is not just that - a path, a user, whitespace - is `None`, which
/// attaches the token to nothing: a value this does not understand must not be read
/// as "the host part of something longer".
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

/// The token this command was given, from the environment or from the first of the
/// files that has one.
///
/// A token that is there but cannot be read is an error that names the file and the
/// reason: the token used to be read with `if let Ok(...)`, so a file that existed
/// and could not be read became a command that ran without credentials, and the
/// caller saw a `401` about a server it could not tell apart from a wrong token. An
/// empty token is the same kind of error: it is a configured credential that would
/// apply to nothing.
fn auth_token() -> Result<Option<String>> {
    if let Ok(value) = std::env::var("ARCHE_TOKEN") {
        let value = value.trim();
        if value.is_empty() {
            bail!("ARCHE_TOKEN is empty: a configured token is not one this client may ignore");
        }
        return Ok(Some(value.to_owned()));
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

/// The first token among `paths`, in order.
fn token_from_files(paths: &[PathBuf]) -> Result<Option<String>> {
    for path in paths {
        match fs::read_to_string(path) {
            Ok(token) => {
                let token = token.trim();
                if token.is_empty() {
                    bail!(
                        "{} is empty: a configured token is not one this client may ignore",
                        path.display()
                    );
                }
                return Ok(Some(token.to_owned()));
            }
            // A file that is not there is simply not a source of the token; every
            // other failure is one this command has to report.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                bail!(
                    "{} cannot be read ({error}): the token was not sent",
                    path.display()
                )
            }
        }
    }
    Ok(None)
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
    /// is attached to has to be the one host the token belongs to - and inside TLS,
    /// where that host name is the one the certificate names.
    #[test]
    fn the_token_goes_to_its_own_host_over_tls_only() {
        assert_eq!(
            authorization_for(
                "https://arche.example.test/repo",
                Some("t"),
                "arche.example.test"
            ),
            Some("Bearer t".to_owned()),
            "the token was not sent to the host it belongs to"
        );
        assert_eq!(
            authorization_for(
                "https://ARCH.EXAMPLE.TEST:443/repo",
                Some("t"),
                "arch.example.test"
            ),
            Some("Bearer t".to_owned()),
            "the host name was compared case-sensitively or without its default port"
        );
        for url in [
            // Another host, whether the URL was typed or a workspace `remote=` was
            // rewritten to it.
            "https://any-host.example/repo",
            // The right host, in the clear.
            "http://arche.example.test/repo",
            // A host name that merely starts with the configured one.
            "https://arche.example.test.example/repo",
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), "arche.example.test"),
                None,
                "{url} was sent the token"
            );
        }
        assert_eq!(
            authorization_for(
                "https://arche.example.test/repo",
                None,
                "arche.example.test"
            ),
            None,
            "a request with no token carried one"
        );
    }

    /// A configured host may name the port, and then only that port is the host the
    /// token belongs to.
    #[test]
    fn a_configured_host_may_name_a_port() {
        assert_eq!(
            authorization_for(
                "https://arche.example.test:8443/repo",
                Some("t"),
                "arche.example.test:8443"
            ),
            Some("Bearer t".to_owned()),
            "a matching port did not carry the token"
        );
        for url in [
            "https://arche.example.test/repo",
            "https://arche.example.test:9443/repo",
        ] {
            assert_eq!(
                authorization_for(url, Some("t"), "arche.example.test:8443"),
                None,
                "{url} was sent a token configured for another port"
            );
        }
        // A configured value that is not a host - a URL, a user, whitespace - names
        // no host, so no request carries the token.
        for configured in [
            "https://arche.example.test",
            "user@arche.example.test",
            "arche.example.test/repos",
            "arche.example.test:not-a-port",
        ] {
            assert_eq!(
                authorization_for("https://arche.example.test/repo", Some("t"), configured),
                None,
                "{configured} was read as a host"
            );
        }
    }

    /// A token with no host would be attached to nothing, and a command that then
    /// answered `401` would look like a bad token instead of a policy that never
    /// applied: it is an error.
    #[test]
    fn a_token_with_no_host_is_refused() {
        for host in [None, Some(""), Some("   ")] {
            let error = match bearer_token_from("t".to_owned(), host) {
                Ok(_) => panic!("a token with no host was accepted"),
                Err(error) => error,
            };
            let message = format!("{error:#}");
            assert!(message.contains(TOKEN_HOST_ENV), "{message}");
        }
        let token = match bearer_token_from("t".to_owned(), Some(" arche.example.test ")) {
            Ok(Some(token)) => token,
            Ok(None) => panic!("a token with a host was not there"),
            Err(error) => panic!("a token with a host was refused: {error:#}"),
        };
        assert_eq!(token.value, "t");
        assert_eq!(token.host, "arche.example.test");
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
}
