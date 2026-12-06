//! The SSH transport: one `ssh` child process per transfer, its commands on stdin and its
//! answers on stdout.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use arche_core::pack::encode_bundle;
use arche_core::protocol::BRANCH_NOT_FOUND;
use arche_core::{CommitHash, Repository};

pub(crate) fn ssh_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let (mut child, mut stdin, mut stdout) = ssh_connect(url)?;
    let bundle = build_push_bundle(repo, force)?;
    let bytes = encode_bundle(&bundle);
    writeln!(stdin, "BUNDLE {}", bytes.len())?;
    stdin.write_all(&bytes)?;
    stdin.flush()?;
    let Some(line) = read_ssh_line(&mut stdout, MAX_LISTED_NAME, "ssh push")? else {
        bail!("ssh push failed: connection closed before response");
    };
    if line != "OK" {
        let error = line.strip_prefix("ERR").map(str::trim).unwrap_or(&line);
        return Err(push_failure("ssh push failed: ".to_owned(), error));
    }
    // As over HTTP: the branch has landed, so this workspace's remote-tracking ref
    // names it now, before the comments whose failure says nothing about the branch
    // ([`record_pushed_refs`]).
    record_pushed_refs(repo, &bundle)?;
    let comments = repo.export_comments()?;
    writeln!(stdin, "COMMENTS {}", comments.len())?;
    stdin.write_all(&comments)?;
    stdin.flush()?;
    let Some(header) = read_ssh_line(&mut stdout, MAX_LISTED_NAME, "ssh push comments")? else {
        bail!("ssh push comments: connection closed before response");
    };
    let len = header
        .strip_prefix("OK ")
        .with_context(|| format!("ssh push comments: {header}"))?;
    let bytes = read_ssh_declared(&mut stdout, len, "ssh push comments")?;
    // As over HTTP: the answer assigns the ids, and a comment added while the push
    // was in flight is not in it, so it is merged into the local store rather than
    // replacing it.
    repo.import_comments(&bytes, true)?;
    drop(stdin);
    ssh_wait(&mut child, "ssh push")?;
    Ok(())
}

/// The record listing of `branch` after `after`, or of every record when it is
/// `None`, one page at a time.
///
/// `PAGELIST` takes the branch (empty for every record) and the cursor, and answers
/// one page. The first answer is either the page, or which of the two answers that
/// are not a listing this is: a server that has no such branch says so
/// ([`BRANCH_NOT_FOUND`]), and a server that does not know `PAGELIST` answers an
/// unknown command - the one case that falls back to the whole listing, the way
/// that server has always answered `LIST`. Any other error is the server saying the
/// listing failed, and following it as a fallback would carry the whole repository
/// past it.
fn ssh_record_listing(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    branch: Option<&str>,
    after: Option<&str>,
) -> Result<RecordListing> {
    writeln!(
        stdin,
        "PAGELIST\t{}\t{}",
        branch.unwrap_or_default(),
        after.unwrap_or_default()
    )?;
    stdin.flush()?;
    let Some(first) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch file list")? else {
        bail!("ssh fetch: connection closed while reading file list");
    };
    if first == format!("ERR {BRANCH_NOT_FOUND}") {
        return Ok(RecordListing::MissingBranch);
    }
    if first.starts_with("ERR unknown command") {
        // Older server without paged listings.
        return ssh_record_listing_whole(stdin, stdout, branch);
    }
    if first.starts_with("ERR") {
        bail!("ssh fetch: {first}");
    }
    let (listing, next) = read_ssh_page(
        stdout,
        Some(&first),
        MAX_LISTING_BODY,
        "ssh fetch file list",
    )?;
    Ok(RecordListing::Names {
        listing,
        next,
        scoped: branch.is_some(),
    })
}

/// The whole record listing, for a server that does not page.
fn ssh_record_listing_whole(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    branch: Option<&str>,
) -> Result<RecordListing> {
    let Some(branch) = branch else {
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        let listing = read_ssh_file_list(stdout)?;
        return Ok(RecordListing::Names {
            listing,
            next: None,
            scoped: false,
        });
    };
    writeln!(stdin, "LIST {branch}")?;
    stdin.flush()?;
    let Some(first) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch file list")? else {
        bail!("ssh fetch: connection closed while reading file list");
    };
    if first == format!("ERR {BRANCH_NOT_FOUND}") {
        return Ok(RecordListing::MissingBranch);
    }
    if first.starts_with("ERR unknown command") {
        // Older server without branch-scoped listing.
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        let listing = read_ssh_file_list(stdout)?;
        return Ok(RecordListing::Names {
            listing,
            next: None,
            scoped: false,
        });
    }
    if first.starts_with("ERR") {
        bail!("ssh fetch: {first}");
    }
    let listing = read_ssh_file_list_after(stdout, Some(&first))?;
    Ok(RecordListing::Names {
        listing,
        next: None,
        scoped: true,
    })
}

/// Whether a line of a listing answer is the other end refusing the request.
///
/// A stdio command answers its frame - a listing, then `END`, or one page and the
/// cursor of the next - or, when it cannot answer at all, one `ERR ...` line with no
/// frame terminator after it, after which the session serves the next command
/// (`arche-server`'s `REFS` answers that way when the ref listing cannot be read, and
/// so does a whole `LIST`). A client that takes that line as a listing name and goes
/// on reading for its `END` waits for a line that is never sent, while the server
/// waits for a command on a session this end keeps open: neither returns, and nothing
/// on either side says so. So the refusal is recognised where the names are read.
///
/// The two kinds of name a listing carries cannot be mistaken for one: a record name
/// is a path through a record tree and holds a `/`, and a ref listing line is a branch
/// name followed by a tab and a hash. `ERR`, alone or followed by a space, is neither.
fn listing_refusal(line: &str) -> bool {
    line == "ERR" || line.starts_with("ERR ")
}

/// Read one page of a stdio listing.
///
/// A page ends with `END` on the last of them and `MORE <cursor>` when the listing
/// goes on, so what the caller gets is the names of this page and where the next
/// one starts. The names come from the other end, and one page is held before the
/// first record of it is fetched: one line may not be longer than
/// [`MAX_LISTED_NAME`] and the page as a whole not larger than `bytes`.
///
/// `first` is the line the caller already read to decide what the answer was, and it
/// is judged here as well: a refusal is a refusal wherever it is read ([`listing_refusal`]).
fn read_ssh_page(
    stdout: &mut impl BufRead,
    first: Option<&str>,
    bytes: usize,
    what: &str,
) -> Result<(String, Option<String>)> {
    let mut listing = String::new();
    let mut pending_line = first.map(str::to_owned);
    loop {
        let line = match pending_line.take() {
            Some(line) => Some(line),
            None => read_ssh_line(stdout, MAX_LISTED_NAME, what)?,
        };
        let Some(line) = line else {
            bail!("{what}: connection closed before END");
        };
        if listing_refusal(&line) {
            bail!("{what}: {line}");
        }
        if line == "END" {
            return Ok((listing, None));
        }
        if let Some(cursor) = line.strip_prefix("MORE ") {
            return Ok((listing, Some(cursor.to_owned())));
        }
        if listing.len() + line.len() + 1 > bytes {
            bail!("{what}: listing is larger than {bytes} bytes");
        }
        listing.push_str(&line);
        listing.push('\n');
    }
}

/// Read a stdio record listing up to its `END`.
///
/// This is the whole listing, which is what a server that does not page answers:
/// one that does is asked page by page ([`read_ssh_page`]).
pub(crate) fn read_ssh_file_list(stdout: &mut impl BufRead) -> Result<String> {
    read_ssh_file_list_after(stdout, None)
}

/// Read a stdio listing to its `END`, with `first` (when given) already read.
///
/// One name may not be longer than [`MAX_LISTED_NAME`] and the listing as a whole
/// not larger than [`MAX_LISTING_BODY`]: the names come from the other end, and the
/// transfer holds all of them before it fetches the first record.
fn read_ssh_file_list_after(stdout: &mut impl BufRead, first: Option<&str>) -> Result<String> {
    read_ssh_listing(stdout, first, MAX_LISTING_BODY, "ssh fetch file list")
}

/// Read an `END`-terminated stdio listing within `bytes` bytes.
///
/// The per-name bound keeps one line from choosing an allocation, and the byte
/// bound keeps a peer that sends many short names from choosing how much this
/// process holds - the way [`MAX_LISTING_BODY`] bounds a listing that arrives over
/// HTTP.
///
/// A listing is not the only answer a listing command gives: one that cannot be
/// computed is answered with a single `ERR ...` line and no `END`, and the session
/// stays open for the next command (see [`listing_refusal`]). That line is read as
/// the refusal it is, because the alternative is a read that waits for an `END`
/// while the other end waits for a command this end still holds the session open
/// for - two processes blocked on each other with nothing to end either.
pub(crate) fn read_ssh_listing(
    stdout: &mut impl BufRead,
    first: Option<&str>,
    bytes: usize,
    what: &str,
) -> Result<String> {
    let mut listing = String::new();
    let mut pending_line = first.map(str::to_owned);
    loop {
        let name = match pending_line.take() {
            Some(name) => Some(name),
            None => read_ssh_line(stdout, MAX_LISTED_NAME, what)?,
        };
        let Some(name) = name else {
            bail!("{what}: connection closed before END");
        };
        if listing_refusal(&name) {
            bail!("{what}: {name}");
        }
        if name == "END" {
            break;
        }
        if listing.len() + name.len() + 1 > bytes {
            bail!("{what}: listing is larger than {bytes} bytes");
        }
        listing.push_str(&name);
        listing.push('\n');
    }
    Ok(listing)
}

/// The SSH (stdio) side of a transfer.
///
/// The session is a child process speaking `REFS` / `PAGELIST` / `GET` / `SOURCE` /
/// `COMMENTS`; the transfer above asks the same questions over it as over HTTP, and
/// what differs is only how one answer is encoded.
struct SshTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl SshTransport {
    fn connect(url: &str) -> Result<Self> {
        let (child, stdin, stdout) = ssh_connect(url)?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout,
        })
    }
}

impl Transport for SshTransport {
    fn refs(&mut self, _failure: Failure) -> Result<Vec<(String, CommitHash)>> {
        {
            let stdin = self.stdin.as_mut().context("ssh session closed")?;
            writeln!(stdin, "REFS")?;
            stdin.flush()?;
        }
        // A ref listing is a listing like the record one: the same bounds keep the
        // other end from choosing how much this process holds for it, and the same
        // refusal rule ends it - a server that cannot read its refs answers one `ERR`
        // line and no `END`, and the sentence it wrote is the whole answer
        // ([`listing_refusal`]). That is why `failure` changes nothing here: the
        // explanation of a failed answer is the line this session already read.
        let listing = read_ssh_listing(&mut self.stdout, None, MAX_LISTING_BODY, "ssh fetch refs")?;
        listed_refs(listing.lines())
    }

    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        ssh_record_listing(stdin, stdout, branch, after)
    }

    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        let what = format!("ssh fetch {relative}");
        writeln!(stdin, "GET {relative}")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, &what)? else {
            bail!("{what}: connection closed before response");
        };
        let Some(len) = header.strip_prefix("OK ") else {
            if header == "ERR record not found" {
                return Ok(None);
            }
            bail!("{what}: {header}");
        };
        Ok(Some(read_ssh_declared(stdout, len, &what)?))
    }

    fn source(&mut self) -> Result<Option<String>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        writeln!(stdin, "SOURCE")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch source")? else {
            bail!("ssh fetch: connection closed before source response");
        };
        let len = header
            .strip_prefix("OK ")
            .with_context(|| format!("ssh fetch source: {header}"))?;
        let bytes = read_ssh_declared(stdout, len, "ssh fetch source")?;
        if bytes.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8(bytes).context("ssh source URL is not UTF-8")?,
        ))
    }

    fn comments(&mut self) -> Result<Option<Vec<u8>>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        writeln!(stdin, "COMMENTS")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch comments")? else {
            bail!("ssh fetch comments: connection closed before response");
        };
        let len = header
            .strip_prefix("OK ")
            .with_context(|| format!("ssh fetch comments: {header}"))?;
        Ok(Some(read_ssh_declared(stdout, len, "ssh fetch comments")?))
    }

    fn finish(&mut self) -> Result<()> {
        // Closing the session is what lets the child finish; the transfer does not
        // wait on the other end while it holds the maintenance guard, and the wait
        // itself is bounded ([`ssh_wait`]).
        drop(self.stdin.take());
        ssh_wait(&mut self.child, "ssh fetch")
    }
}

/// And the entry point every caller uses for an SSH remote.
pub(crate) fn ssh_fetch(
    repo: &Repository,
    url: &str,
    branch: Option<&str>,
) -> Result<FetchTransfer> {
    let mut transport = SshTransport::connect(url)?;
    fetch_over(repo, branch, &mut transport)
}

fn ssh_connect(url: &str) -> Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let (authority, port, path) = parse_ssh_url(url)?;
    let args = ssh_command_args(port.as_deref(), &authority, &path)?;
    let mut child = Command::new("ssh")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawn ssh to {authority}"))?;
    let stdin = child.stdin.take().context("ssh stdin")?;
    let stdout = child.stdout.take().context("ssh stdout")?;
    Ok((child, stdin, BufReader::new(stdout)))
}

/// How long `ssh` may take to connect and authenticate before it gives up.
///
/// Without it a host that does not answer - a blackholed address, a SYN that is
/// dropped in the middle - is left to the kernel's TCP timeout, and this command
/// waits for as long as the network decides.
const SSH_CONNECT_TIMEOUT_SECS: u32 = 30;

/// How often `ssh` asks the other end whether the connection is still alive, and how
/// many of those may go unanswered before it gives up.
///
/// Together they bound a peer that stops answering after the session is up - a
/// forced command that hangs, an `sshd` that is killed - at about two minutes: the
/// commands below read the session's answers with no bound of their own, so this is
/// what turns "the remote stopped talking" into the end of the child process and a
/// read that returns. The numbers are the ones that fit under `agentd`'s fallback of
/// five minutes without output, which `progress.rs`'s 30-second heartbeat otherwise
/// keeps away, so a stuck session ends here first and with an error.
const SSH_SERVER_ALIVE_INTERVAL_SECS: u32 = 30;

/// See [`SSH_SERVER_ALIVE_INTERVAL_SECS`].
const SSH_SERVER_ALIVE_COUNT_MAX: u32 = 4;

/// How long a finished session may take to exit.
///
/// Every answer the transfer needed has been read when [`ssh_wait`] is called, so
/// what is left is `ssh` closing the channel and the remote's command exiting: a
/// wait whose length the remote would otherwise decide.
const SSH_EXIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How often [`ssh_wait`] looks again while the child is still there.
const SSH_WAIT_POLL: Duration = Duration::from_millis(50);

/// The arguments `ssh` is started with, for a remote at `authority` serving `root`.
///
/// The options are the bound on the three ways a session can otherwise hang: without
/// `BatchMode` a host key that is not in `known_hosts` or a key that needs a
/// passphrase makes `ssh` ask on the terminal, while this process waits on the
/// session's pipes for an answer that cannot come; `ConnectTimeout` bounds the
/// connection itself; the two `ServerAlive` options end a session whose peer stopped
/// answering. `ssh_wait` bounds the exit.
fn ssh_command_args(port: Option<&str>, authority: &str, root: &str) -> Result<Vec<String>> {
    // Never ask anything: the pipes this process holds are the protocol's, and a
    // question written to the terminal is a command that never returns.
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"),
        "-o".to_owned(),
        format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL_SECS}"),
        "-o".to_owned(),
        format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
    ];
    if let Some(port) = port {
        args.push("-p".to_owned());
        args.push(port.to_owned());
    }
    args.push(authority.to_owned());
    args.push("arche".to_owned());
    args.push("serve".to_owned());
    args.push("--stdio".to_owned());
    args.push("--root".to_owned());
    // Not a plain argument: see [`shell_word`].
    args.push(shell_word(root)?);
    Ok(args)
}

/// `root` as one shell word, for a command line a remote shell splits again.
///
/// `ssh` does not pass these arguments to the other end as arguments: it joins them
/// with spaces into one command line, which the remote's shell parses. So a path
/// given as one `.arg()` is not one word there - `/srv/arche/project a` becomes
/// `--root /srv/arche/project` and an extra `a` - and a path holding `;`, `$(...)`,
/// backticks or quotes is a command this client runs as the account the key was
/// authorised for. `check_ssh_authority` guards the same boundary for the authority;
/// this is the path half of it (design.md §14.4: the producer quotes shell words,
/// and refuses what cannot be quoted).
///
/// Single quotes are what makes every other byte literal. A `'` cannot be written
/// inside single quotes, and CR or LF would end the command line (or the line above
/// it), so a path holding one is refused with the path in the message instead of
/// being silently cut into something else.
fn shell_word(root: &str) -> Result<String> {
    if let Some(bad) = root
        .chars()
        .find(|ch| matches!(ch, '\'' | '\r' | '\n' | '\0'))
    {
        bail!(
            "ssh url path {root:?} holds {bad:?}, which cannot be given to the remote shell as one \
             word"
        );
    }
    Ok(format!("'{root}'"))
}

/// Wait for the child to exit, but not for as long as the other end likes.
///
/// Every answer has been read by the time this is called, so the remaining wait is
/// the remote's command ending. `ServerAlive` normally ends a peer that stopped
/// answering; this is the bound for an `ssh` that does not, and the error says the
/// command can be run again rather than leaving it hanging.
fn ssh_wait(child: &mut Child, what: &str) -> Result<()> {
    let deadline = Instant::now() + SSH_EXIT_TIMEOUT;
    loop {
        if child
            .try_wait()
            .with_context(|| format!("{what}: wait for ssh"))?
            .is_some()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "{what}: the ssh session did not exit within {} s - run the command again",
                SSH_EXIT_TIMEOUT.as_secs()
            );
        }
        thread::sleep(SSH_WAIT_POLL);
    }
}

fn parse_ssh_url(url: &str) -> Result<(String, Option<String>, String)> {
    let rest = url.strip_prefix("ssh://").context("invalid ssh url")?;
    let (authority, path) = rest.split_once('/').context("ssh url has no path")?;
    if path.is_empty() {
        bail!("ssh url has an empty path");
    }
    let (authority, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port.to_owned())),
        None => (authority, None),
    };
    if let Some(port) = &port {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            bail!("ssh url has an invalid port {port:?}");
        }
        if port.parse::<u16>().is_err() {
            bail!("ssh url has a port outside 1..=65535: {port:?}");
        }
    }
    check_ssh_authority(authority)?;
    Ok((authority.to_owned(), port, format!("/{path}")))
}

/// Refuse an authority that is not a host name, because it becomes `ssh`'s first argument.
///
/// `ssh` parses its arguments with getopt, which treats anything starting with `-` as an
/// option and reorders positional arguments, so `ssh://-oProxyCommand=<command>/repo` would
/// make `ssh` run that command as the transport. The URL comes from the command line and
/// from `remote=` in a workspace's config, so the check has to be here, on the way from
/// text to the child process's argv.
fn check_ssh_authority(authority: &str) -> Result<()> {
    if authority.is_empty() {
        bail!("ssh url has an empty host");
    }
    // `user@host`, and no more than one `@`.
    let mut parts = authority.split('@');
    let user = parts.next().unwrap_or_default();
    let host = parts.next().unwrap_or(user);
    if parts.next().is_some() {
        bail!("ssh url host {authority:?} is not a host name");
    }
    // A name is made of what a host name and an account name are made of: no leading `-`
    // (which `ssh` would read as an option), no whitespace, no `%`, nothing that ends up in
    // an error message as a second thing.
    let named = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    };
    if host.is_empty() || !named(host) {
        bail!("ssh url host {authority:?} is not a host name");
    }
    if !user.is_empty() && !named(user) {
        bail!("ssh url user in {authority:?} is not an account name");
    }
    Ok(())
}

use crate::fetch::FetchTransfer;
use crate::fetch::fetch_over;
use crate::push::build_push_bundle;
use crate::push::push_failure;
use crate::push::record_pushed_refs;
use crate::transport::Failure;
use crate::transport::MAX_LISTED_NAME;
use crate::transport::MAX_LISTING_BODY;
use crate::transport::MAX_RESPONSE_BODY;
use crate::transport::RecordListing;
use crate::transport::Transport;
use crate::transport::listed_refs;
/// Read the body declared by an `OK <len>` line.
///
/// `declared` is the other end's number, so it is bounded before it is turned
/// into an allocation; the device then has to deliver all of it, because the
/// declared length frames everything the session reads after the body.
fn read_ssh_declared(stdout: &mut impl Read, declared: &str, what: &str) -> Result<Vec<u8>> {
    let len: usize = declared
        .trim()
        .parse()
        .with_context(|| format!("{what}: invalid byte count {declared:?}"))?;
    if len > MAX_RESPONSE_BODY {
        bail!("{what}: declared {len} bytes, more than {MAX_RESPONSE_BODY}");
    }
    let mut bytes = vec![0u8; len];
    stdout
        .read_exact(&mut bytes)
        .with_context(|| format!("{what}: expected {len} bytes"))?;
    Ok(bytes)
}

/// Read one line of a stdio listing without letting the other end decide how much
/// this process holds.
///
/// `read_line` grows its buffer until it finds a newline, so a peer that never
/// sends one - or sends a name of any length - chooses the allocation. The line
/// is read through the buffer instead, and a line over `limit` is an error: the
/// stream is out of step and what follows cannot be read as protocol.
fn read_ssh_line(stdout: &mut impl BufRead, limit: usize, what: &str) -> Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let available = stdout.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                bail!("{what}: connection closed inside a line");
            };
        }
        let (take, terminated) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (available.len(), false),
        };
        if line.len() + take > limit {
            bail!("{what}: line is longer than {limit} bytes");
        }
        line.extend_from_slice(&available[..take]);
        stdout.consume(take);
        if terminated {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn an_ssh_url_names_a_host_and_a_path() {
        let (host, port, path) = parse_ssh_url("ssh://foundry@example.test:2222/repos/a").unwrap();
        assert_eq!(host, "foundry@example.test");
        assert_eq!(port.as_deref(), Some("2222"));
        assert_eq!(path, "/repos/a");

        let (host, port, path) = parse_ssh_url("ssh://example.test/repos/a").unwrap();
        assert_eq!(host, "example.test");
        assert!(port.is_none());
        assert_eq!(path, "/repos/a");
    }

    /// `ssh` reads its arguments with getopt, so an authority starting with `-` would be
    /// taken as an option and run whatever it names as the transport.
    #[test]
    fn an_authority_that_is_an_ssh_option_is_refused() {
        for url in [
            "ssh://-oProxyCommand=sh -c id/repo",
            "ssh://-F/etc/ssh/ssh_config/repo",
            "ssh://user@-oProxyCommand=id/repo",
            "ssh://host name/repo",
            "ssh://host%20name/repo",
            "ssh://user@@host/repo",
        ] {
            let error = parse_ssh_url(url)
                .expect_err(&format!("{url} should not reach ssh"))
                .to_string();
            assert!(error.contains("ssh url"), "{url}: {error}");
        }
    }

    #[test]
    fn a_port_that_is_not_a_number_is_refused() {
        for url in [
            "ssh://host:/repo",
            "ssh://host:22a/repo",
            "ssh://host:70000/repo",
        ] {
            let error = parse_ssh_url(url)
                .expect_err("a port must be a number")
                .to_string();
            assert!(error.contains("port"), "{url}: {error}");
        }
    }

    #[test]
    fn reads_the_whole_file_list_before_getting_files() {
        let mut text = String::new();
        for index in 0..500 {
            text.push_str(&format!("objects/{index:04}/record\n"));
        }
        text.push_str("END\n");
        let mut reader = Cursor::new(text.into_bytes());
        let listing = read_ssh_file_list(&mut reader).unwrap();
        let files = listing.lines().collect::<Vec<_>>();
        assert_eq!(files.len(), 500);
        assert_eq!(files.last().unwrap(), &"objects/0499/record");
    }

    /// A listing line is read through the buffer, so a peer that never sends a
    /// newline - or names a record with a line of any length - cannot decide how
    /// much this process allocates for it.
    #[test]
    fn a_listing_line_beyond_the_limit_is_refused() {
        let mut reader = Cursor::new(format!("{}\n", "a".repeat(MAX_LISTED_NAME + 1)).into_bytes());
        let error = read_ssh_file_list(&mut reader).expect_err("an unbounded line was accepted");
        assert!(format!("{error:#}").contains("longer than"), "{error:#}");
    }

    #[test]
    fn rejects_a_file_list_that_ends_without_end() {
        let mut reader = Cursor::new(b"objects/0001/record\n".to_vec());
        assert!(read_ssh_file_list(&mut reader).is_err());
    }

    /// The line bound and the name count are two limits whose product the other
    /// end still decides, and the HTTP side bounds the same names by the body that
    /// brings them. A listing of many short names is refused here for the same
    /// reason: what is read is held as one listing, then queued, then checked
    /// against the names already seen.
    #[test]
    fn a_listing_beyond_the_byte_budget_is_refused() {
        let name = format!("objects/ab/cd/{}\n", "ab".repeat(32));
        let mut text = String::new();
        while text.len() <= 1024 {
            text.push_str(&name);
        }
        text.push_str("END\n");
        let mut reader = Cursor::new(text.into_bytes());
        let error = read_ssh_listing(&mut reader, None, 1024, "ssh fetch file list")
            .expect_err("a listing larger than its budget was accepted");
        assert!(format!("{error:#}").contains("larger than"), "{error:#}");
    }

    /// A listing that fits the budget is read whole, including the first line when
    /// the caller has already read it.
    #[test]
    fn a_listing_within_the_budget_is_read_whole() {
        let text = "objects/ab/cd/first\nsymbols/ab/cd/second\nEND\n";
        let mut reader = Cursor::new(text.as_bytes());
        let mut already = Cursor::new(text.as_bytes());
        let mut first = String::new();
        already.read_line(&mut first).unwrap();
        let listing =
            read_ssh_listing(&mut reader, None, MAX_LISTING_BODY, "ssh fetch file list").unwrap();
        assert_eq!(listing.lines().count(), 2);
        let listing = read_ssh_listing(
            &mut already,
            Some(first.trim_end()),
            MAX_LISTING_BODY,
            "ssh fetch file list",
        )
        .unwrap();
        assert_eq!(
            listing, "objects/ab/cd/first\nsymbols/ab/cd/second\n",
            "the first line the caller read was not part of the listing"
        );
    }

    /// A listing command that cannot answer gives one `ERR ...` line and no `END`, and the
    /// session goes on with the next command: the line is the answer, not a name. A reader
    /// that took it as a name and went on waiting for `END` would wait for a line the other
    /// end never sends while that end waits for a command this one still holds the session
    /// open for - both blocked, with nothing to end either.
    #[test]
    fn a_listing_refused_by_the_remote_ends_the_read() {
        /// An answer that is one refusal line and then nothing more: the other end has not
        /// closed its side, so the only thing a reader can do wrong here is ask again.
        struct RefusalThenTheNextCommand(Option<&'static [u8]>);

        impl std::io::Read for RefusalThenTheNextCommand {
            fn read(&mut self, _bytes: &mut [u8]) -> std::io::Result<usize> {
                panic!("the reader waited for END after the remote refused the listing")
            }
        }

        impl std::io::BufRead for RefusalThenTheNextCommand {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                match self.0 {
                    Some(line) => Ok(line),
                    None => {
                        panic!("the reader waited for END after the remote refused the listing")
                    }
                }
            }

            fn consume(&mut self, amount: usize) {
                let line = self.0.expect("a consumed line was there to consume");
                let rest = &line[amount..];
                self.0 = (!rest.is_empty()).then_some(rest);
            }
        }

        let refusal = "ERR the refs of this repository cannot be read\n";
        let mut reader = RefusalThenTheNextCommand(Some(refusal.as_bytes()));
        let error = read_ssh_listing(&mut reader, None, MAX_LISTING_BODY, "ssh fetch refs")
            .expect_err("a refusal was read as a listing");
        let message = format!("{error:#}");
        assert!(
            message.contains("cannot be read"),
            "the words of the refusal were not reported: {message}"
        );

        // The same rule for the whole-listing shape the same read serves, and for a page
        // whose first line the caller had already read.
        let mut reader = RefusalThenTheNextCommand(Some(refusal.as_bytes()));
        let error = read_ssh_file_list(&mut reader).expect_err("a refusal was read as a listing");
        assert!(format!("{error:#}").contains("cannot be read"), "{error:#}");
    }

    /// The remote path is one shell word: it is quoted here, where it still is one
    /// word, because `ssh` joins its arguments into a command line the remote shell
    /// splits again.
    #[test]
    fn the_remote_path_is_one_shell_word() {
        let (authority, port, path) =
            parse_ssh_url("ssh://foundry@example.test/srv/arche/project a").unwrap();
        let args = ssh_command_args(port.as_deref(), &authority, &path).unwrap();
        assert_eq!(
            args.last().unwrap(),
            &"'/srv/arche/project a'",
            "the remote path was not quoted as one word"
        );
        // The characters a shell would act on are literal inside the word.
        for path in [
            "/srv/arche/a;id",
            "/srv/arche/$(id)",
            "/srv/arche/`id`",
            "/srv/arche/a\"b",
            "/srv/arche/a\\\\b",
        ] {
            let word = shell_word(path).unwrap();
            assert_eq!(word, format!("'{path}'"), "{path} was not quoted literally");
            assert!(
                word.starts_with('\'') && word.ends_with('\''),
                "{path}: {word}"
            );
            assert_eq!(word.matches(';').count(), path.matches(';').count());
        }
        // A plain path and the authority are unchanged in what they mean: the
        // authority is still one argument `ssh` reads as a host, and the path one
        // word `--root` takes.
        let args = ssh_command_args(None, "foundry@example.test", "/repos/a").unwrap();
        assert!(args.contains(&"foundry@example.test".to_owned()));
        assert_eq!(args.last().unwrap(), &"'/repos/a'");
    }

    /// A path that cannot be written as one single-quoted word is refused, in words
    /// that name it, instead of being cut into a different command.
    #[test]
    fn a_path_that_cannot_be_quoted_is_refused() {
        for path in [
            "/srv/arche/it's",
            "/srv/arche/a\rb",
            "/srv/arche/a\nb",
            "/srv/arche/a\0b",
        ] {
            let error =
                shell_word(path).expect_err(&format!("{path:?} was given to the remote shell"));
            let message = format!("{error:#}");
            assert!(message.contains("ssh url path"), "{path:?}: {message}");
            assert!(message.contains("remote shell"), "{path:?}: {message}");
        }
        // The URL still parses - the refusal is at the boundary where the word is
        // written, so it covers the path from `remote=` and from the command line
        // alike.
        let (authority, port, path) = parse_ssh_url("ssh://host/srv/a;id").unwrap();
        assert_eq!(path, "/srv/a;id");
        assert!(ssh_command_args(port.as_deref(), &authority, &path).is_ok());
        let (authority, port, path) = parse_ssh_url("ssh://host/srv/it's").unwrap();
        assert!(
            ssh_command_args(port.as_deref(), &authority, &path).is_err(),
            "a path with a quote reached ssh"
        );
    }

    /// Nothing `ssh` is started with can make it ask a question, and every wait it
    /// owns is bounded: the connection timeout, the two keepalive values, and the
    /// batch mode that turns an unrecorded host key or a passphrase into a failure.
    #[test]
    fn the_ssh_call_is_bounded_and_never_asks_anything() {
        let args = ssh_command_args(Some("2222"), "foundry@example.test", "/repos/a").unwrap();
        assert_eq!(
            args,
            vec![
                "-o".to_owned(),
                "BatchMode=yes".to_owned(),
                "-o".to_owned(),
                format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"),
                "-o".to_owned(),
                format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL_SECS}"),
                "-o".to_owned(),
                format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
                "-p".to_owned(),
                "2222".to_owned(),
                "foundry@example.test".to_owned(),
                "arche".to_owned(),
                "serve".to_owned(),
                "--stdio".to_owned(),
                "--root".to_owned(),
                "'/repos/a'".to_owned(),
            ]
        );
        // The bounds are worth something next to the fallback they have to fit under
        // (`agentd` ends a command after five minutes without output).
        let bounded = Duration::from_secs(
            u64::from(SSH_CONNECT_TIMEOUT_SECS)
                + u64::from(SSH_SERVER_ALIVE_INTERVAL_SECS) * u64::from(SSH_SERVER_ALIVE_COUNT_MAX),
        );
        assert!(
            bounded < Duration::from_secs(300),
            "the ssh bounds outlast agentd's fallback"
        );
        assert!(SSH_EXIT_TIMEOUT < Duration::from_secs(300));
    }
}
