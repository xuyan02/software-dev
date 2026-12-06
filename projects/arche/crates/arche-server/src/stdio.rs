//! The stdio transport: one session, its commands and their answers.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};

use arche_core::Repository;
use arche_core::pack::decode_bundle;
use arche_core::protocol::{BRANCH_NOT_FOUND, valid_record_path};

use crate::answers::{
    CommentsAnswer, INVALID_RECORD_NAME, ListingAnswer, ListingRequest, RecordAnswer, RefListing,
    answer_room_message, comments_answer, comments_import_with, listing_answer,
    listing_too_large_message, record_answer, ref_listing_answer, too_large_message,
};
use crate::body::{Body, HeldBytes, MAX_ANSWER_BODY, MAX_IN_FLIGHT_ANSWERS};
use crate::options::ServerOptions;
use crate::push::{
    MAX_REF_LINE, Push, PushPolicy, RefUpdate, RefUpdates, push_updates, stage_bundle,
};
use crate::routes::RECORD_WRITES_NEED_A_SESSION;
use crate::session::{PushSession, SessionFull};

/// How a client of this transport opens a push session: the command line it sends
/// (`run_stdio`'s `PUSH ` branch, [`PushSession::open`] behind it).
///
/// It is the stdio half of [`RECORD_WRITES_NEED_A_SESSION`]'s answer: the rule is one, the
/// way to open a session is each transport's own, and this transport's is not HTTP's
/// `?push=` query parameter.
const SESSION_HINT: &str = "open one with PUSH";

/// Write one comment-store answer, as the stdio transport frames it: the length of the table,
/// then the table itself.
///
/// Both `COMMENTS` commands answer with a table - the one this repository has, and the one it
/// merged from the store it was sent - so the frame is written once for both, and what decides
/// whether there is a table to write is [`comments_answer`]'s rule, the same one HTTP answers
/// the same two requests under. A table too large for one answer, or one this session has no
/// room for, is the `ERR` line HTTP sends as the body of its `413` and `503`.
pub(crate) fn write_comment_store(output: &mut dyn Write, answer: CommentsAnswer) -> Result<()> {
    match answer {
        CommentsAnswer::Body(body) => {
            writeln!(output, "OK {}", body.as_bytes().len())?;
            output.write_all(body.as_bytes())?;
        }
        CommentsAnswer::TooLarge => write_error(output, &anyhow!(too_large_message()))?,
        CommentsAnswer::Busy => write_error(output, &anyhow!(answer_room_message()))?,
    }
    Ok(())
}

pub(crate) fn write_error(output: &mut dyn Write, error: &anyhow::Error) -> Result<()> {
    let message = format!("{error:#}").replace(['\r', '\n'], " ");
    writeln!(output, "ERR {message}")?;
    output.flush()?;
    Ok(())
}

/// Write one listing answer, as the stdio transport frames it: the names, then the
/// `END` line every stdio answer ends with.
///
/// The three stdio commands that read a listing (`PAGELIST`, `LIST`, `LIST <branch>`)
/// share this, so the way a listing ends is written once instead of once per command;
/// `PAGELIST` carries the page marker line already
/// ([`arche_core::protocol::listing_page`], the one cut of a page out of a listing that both
/// transports ask for).
pub(crate) fn write_listing(output: &mut dyn Write, answer: ListingAnswer) -> Result<()> {
    match answer {
        // A page ends with its own marker line ([`listing_page`]), so it is written as
        // it is; a whole listing is ended here, because that is the frame this
        // transport gives every answer.
        ListingAnswer::Page(body) => output.write_all(body.as_bytes())?,
        ListingAnswer::Whole(body) => {
            output.write_all(body.as_bytes())?;
            output.write_all(b"END\n")?;
        }
        ListingAnswer::MissingBranch => writeln!(output, "ERR {BRANCH_NOT_FOUND}")?,
        ListingAnswer::InvalidBranch(error) => write_error(output, &anyhow!(error))?,
        // The one sentence for a listing that does not fit, written by [`crate::answers`] (the
        // module the rule lives in) and the same one HTTP sends as the body of its `413`.
        ListingAnswer::TooLarge => write_error(output, &anyhow!(listing_too_large_message()))?,
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioIdentity {
    /// An ordinary client: a protected branch is theirs to read, not to move.
    Client,
    /// The admin: the same pushes the HTTP admin token allows.
    Admin,
}

impl StdioIdentity {
    /// How this session's identity is named in the line it starts with.
    pub(crate) fn name(self) -> &'static str {
        match self {
            StdioIdentity::Client => "client",
            StdioIdentity::Admin => "admin",
        }
    }
}

/// Serve one repository over stdin/stdout, as `arche serve --stdio` does. Blocks until EOF.
///
/// The options are the same policy an HTTP server is started with - the root, and the
/// branches only the admin may move - and `identity` says who this session is
/// ([`StdioIdentity`]): the two transports are configured with one value and judged by one
/// rule (`PushPolicy::check`).
pub fn serve_stdio(options: &ServerOptions, identity: StdioIdentity) -> Result<()> {
    let stdin = std::io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let mut output = std::io::stdout();
    run_stdio(options, identity, &mut input, &mut output)
}

/// Most bytes one stdio command line may occupy.
pub(crate) const MAX_COMMAND_LINE: usize = 4096;

/// One line of stdio input.
pub(crate) enum StdioLine {
    /// The line, without its terminator.
    Line(String),
    /// A line longer than the limit; it was read to its newline and dropped so the
    /// next command still starts where the client put it.
    TooLong,
    /// The stream ended.
    End,
}

/// Read one line without letting the client decide how much memory the server
/// holds.
///
/// `read_line` grows its buffer until it finds a newline, so a client that never
/// sends one has the process - which serves every repository under the root - to
/// itself. The bytes of a line that is over the limit are read and dropped for the
/// same reason the line has to be read at all: the next command starts after it.
pub(crate) fn read_line_bounded(input: &mut impl BufRead, limit: usize) -> Result<StdioLine> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            return Ok(if too_long {
                StdioLine::TooLong
            } else if line.is_empty() {
                StdioLine::End
            } else {
                StdioLine::Line(String::from_utf8_lossy(&line).into_owned())
            });
        }
        let (take, terminated) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (available.len(), false),
        };
        if !too_long {
            if line.len() + take > limit {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..take]);
            }
        }
        input.consume(take);
        if terminated {
            return Ok(if too_long {
                StdioLine::TooLong
            } else {
                // The terminator is not part of the command.
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                StdioLine::Line(String::from_utf8_lossy(&line).into_owned())
            });
        }
    }
}

/// Read the bytes a stdio command declared, up to `limit`.
///
/// The length comes from the client, so it is bounded before anything is
/// allocated; the payload then has to arrive in full, because the declared length
/// is what frames every command after it.
pub(crate) fn read_declared(
    input: &mut impl Read,
    declared: &str,
    limit: usize,
) -> Result<Vec<u8>> {
    let len: usize = declared
        .trim()
        .parse()
        .with_context(|| format!("invalid byte count {declared:?}"))?;
    if len > limit {
        bail!("declared {len} bytes, more than {limit}");
    }
    let mut bytes = vec![0u8; len];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Read one `REFSET` block, up to its `END`.
///
/// The block comes from the client and is held in memory until the refs are
/// checked, so its line count and its line length are bounded: a client that keeps
/// sending ref lines without an `END` would otherwise grow the process until it is
/// killed. A refusal does not end the connection by itself - the rest of the block
/// is read and dropped, so the stream stays in step with the client - and is
/// returned once the block ends. `None` means the client closed the session before
/// `END`.
pub(crate) fn read_refset(input: &mut impl BufRead) -> Result<Option<Vec<RefUpdate>>> {
    let mut refs = RefUpdates::default();
    loop {
        let line = match read_line_bounded(input, MAX_REF_LINE)? {
            StdioLine::End => return Ok(None),
            StdioLine::TooLong => {
                refs.too_long();
                continue;
            }
            StdioLine::Line(line) => line,
        };
        let line = line.trim_end_matches('\r');
        if line == "END" {
            return refs.finish().map(Some);
        }
        refs.line(line);
    }
}

/// The commands of one stdio session, over a pair of streams.
///
/// Split from [`serve_stdio`] only so a session can be driven without owning the process's
/// stdin and stdout (a test does); the commands, their answers and the rules behind them
/// are the same either way.
pub(crate) fn run_stdio(
    options: &ServerOptions,
    identity: StdioIdentity,
    input: &mut impl BufRead,
    output: &mut dyn Write,
) -> Result<()> {
    // The room this session has for the answers it writes: a stdio session answers one command
    // at a time, so what it holds of the process is one answer - counted here the way an HTTP
    // server counts the answers of every connection against one room, because a record it
    // answers with can be a pack, which is a record set
    // ([`crate::answers::record_answer`]).
    let answers = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
    run_stdio_with(options, identity, input, output, &answers, MAX_ANSWER_BODY)
}

/// [`run_stdio`] over the room this session has for its answers and the bound one comment-store
/// answer carries, so a test can fill either: a store over the bound, or one under a room that is
/// already full, is a `COMMENTS` command that writes nothing
/// ([`crate::answers::comments_import_with`]).
fn run_stdio_with(
    options: &ServerOptions,
    identity: StdioIdentity,
    input: &mut impl BufRead,
    output: &mut dyn Write,
    answers: &Arc<HeldBytes>,
    comment_answer: usize,
) -> Result<()> {
    options.validate()?;
    // A stdio session has no listening line to carry the policy, and its identity is the
    // half of the rule an HTTP client states per request: both are said once, on stderr
    // (stdout is the protocol), so "which branches are protected" and "who this session
    // is" are readable from the session itself instead of inferred from the forced
    // command that started it.
    eprintln!(
        "arche-server: stdio session as {} (protected branches: {})",
        identity.name(),
        options.protected_line()
    );
    let repo = Repository::open(&options.root)?;
    // One branch rule for every push this session commits: the protected branches are the
    // server's, and the identity is the process's ([`StdioIdentity`]), never a command's.
    let policy = PushPolicy::new(options.protected.clone(), identity == StdioIdentity::Admin);
    // The staging area of the push session this connection has open, if any. It is
    // dropped with the connection, so a session that ends without `REFSET` gives
    // its records up instead of leaving them in `incoming/`.
    let mut session: Option<Arc<PushSession>> = None;
    loop {
        let line = match read_line_bounded(input, MAX_COMMAND_LINE)? {
            StdioLine::End => return Ok(()),
            StdioLine::TooLong => {
                writeln!(
                    output,
                    "ERR command line is longer than {MAX_COMMAND_LINE} bytes"
                )?;
                output.flush()?;
                continue;
            }
            StdioLine::Line(line) => line,
        };
        let line = line.trim_end_matches('\r');
        if let Some(declared) = line.strip_prefix("BUNDLE ") {
            let bytes = match read_declared(input, declared, Body::Bundle.limit()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    // The declared length frames the rest of the stream, so a
                    // session that got it wrong cannot be resynchronised.
                    write_error(output, &error)?;
                    return Ok(());
                }
            };
            let result = (|| -> Result<()> {
                let bundle = decode_bundle(&bytes)?;
                let updates = push_updates(&bundle)?;
                // The bundle lands in a session of its own, so a bundle that fails
                // half-way gives the records it wrote up instead of leaving them
                // in `incoming/`. Committing it - judging the branch rule,
                // publishing the records and moving the refs under one guard - is
                // the same step HTTP takes.
                let session = PushSession::open(&repo)?;
                stage_bundle(&session, &bundle)?;
                Push::new(Some(session), updates, "SSH bundle push", policy.clone()).commit(&repo)
            })();
            match result {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(output, &error)?;
                }
            }
            output.flush()?;
        } else if line == "PUSH" || line.starts_with("PUSH ") {
            // The command is the one the server tells clients to send ([`SESSION_HINT`]); what
            // may follow it is not read (no name here is compared, checked or used as a path) -
            // a stdio connection holds one session, so there is no second client to keep out of
            // an area and nothing a name could choose. What the command does is drop the session
            // this connection has, records and all, and let the server name and lease a new one
            // ([`PushSession::open`]) - whether or not that new one can be made, because the
            // command asked for a new one.
            session = None;
            // The area or its lease may not be writable (this server's failure), and the
            // command line was read in full, so what this command gets is an `ERR` line and
            // the session goes on: a client can retry `PUSH` or read what it already has.
            // A command is one answer, so the session it opens is answered with its own
            // `OK` line as well - otherwise the `ERR` of a failed `PUSH` would be read as
            // the answer to the command after it.
            match PushSession::open(&repo) {
                Ok(open) => {
                    session = Some(open);
                    output.write_all(b"OK\n")?;
                }
                Err(error) => write_error(output, &error)?,
            }
            output.flush()?;
        } else if line == "COMMENTS" {
            // A comment store travels whole, so how large the answer is belongs to the store:
            // it is answered under the same rule HTTP's `GET comments` is
            // ([`comments_answer`]), which is why a table too large for one answer - or one
            // this session has no room for - is an `ERR` line here instead of being written
            // out because a session happens to build it in memory anyway.
            //
            // A store this server cannot read is this command's failure and not the session's
            // end: the same failure HTTP answers `500`, and the session still serves `REFS`,
            // `LIST` and `GET` afterwards.
            let table = match repo.export_comments() {
                Ok(table) => table,
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            write_comment_store(output, comments_answer(table, answers))?;
            output.flush()?;
        } else if let Some(declared) = line.strip_prefix("COMMENTS ") {
            // The declared length frames the rest of the stream, so the store is read in full
            // before anything is decided about it - which is what lets a merge that fails be
            // answered with an `ERR` line instead of ending the session: the stream is still
            // in step with the client.
            let bytes = match read_declared(input, declared, Body::Comments.limit()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(output, &error)?;
                    return Ok(());
                }
            };
            // The merge and its answer are one step, and it is HTTP's `PUT comments` step
            // ([`crate::answers::comments_import_with`]): the merged table is what is answered, so
            // a store that is already past the bound and a command the process has no room for are
            // refused before the store is written - that `413` line, and the `503`, is a command
            // that wrote nothing and may be sent again, instead of one whose bytes landed and whose
            // answer could never be given. The one `413` that follows a write is a merge that
            // carried the store past the bound: those bytes did land, and the table they made is
            // the one every later answer refuses.
            match comments_import_with(&repo, &bytes, answers, comment_answer) {
                Ok(answer) => write_comment_store(output, answer)?,
                // A merge can fail on what the client sent (a table this version cannot read)
                // or on this repository's store (a lock or a publish that cannot be written).
                // HTTP's `PUT comments` answers both with `500` and the reason in the body;
                // here the answer is one `ERR` line with the same reason, and the session goes
                // on either way.
                Err(error) => write_error(output, &error)?,
            }
            output.flush()?;
        } else if line == "REFS" {
            // The same listing HTTP answers as its body; only the `END` line, the
            // frame every stdio command ends with, belongs to this transport.
            let body = match ref_listing_answer(&repo, answers) {
                Ok(RefListing::Body(body)) => body,
                Ok(RefListing::TooLarge) => {
                    write_error(output, &anyhow!(too_large_message()))?;
                    output.flush()?;
                    continue;
                }
                Ok(RefListing::Busy) => {
                    write_error(output, &anyhow!(answer_room_message()))?;
                    output.flush()?;
                    continue;
                }
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            output.write_all(body.as_bytes())?;
            output.write_all(b"END\n")?;
            output.flush()?;
        } else if let Some(rest) = line.strip_prefix("PAGELIST\t") {
            // One page of the record listing: the names after a cursor, and whether
            // the listing goes on - the answer HTTP gives to `?after=`, from the
            // same implementation ([`listing_answer`]).
            let (branch, after) = rest.split_once('\t').unwrap_or((rest, ""));
            let answer = match listing_answer(
                &repo,
                (!branch.is_empty()).then_some(branch),
                ListingRequest::Page {
                    after: (!after.is_empty()).then_some(after),
                },
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            write_listing(output, answer)?;
            output.flush()?;
        } else if line == "LIST" || line.starts_with("LIST ") {
            // The whole listing, for a client that does not page. It goes through the
            // same implementation as `PAGELIST` and HTTP's `GET /files`, and is
            // answered only while it fits one answer's budget: a listing whose size is
            // the repository's size is what paging exists to avoid, and a client that
            // is told so has to ask page by page.
            let branch = line.strip_prefix("LIST ").map(str::trim);
            let answer = match listing_answer(
                &repo,
                branch.filter(|branch| !branch.is_empty()),
                ListingRequest::Whole,
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            write_listing(output, answer)?;
            output.flush()?;
        } else if line == "SOURCE" {
            let url = repo.source_url().unwrap_or_default();
            writeln!(output, "OK {}", url.len())?;
            output.write_all(url.as_bytes())?;
            output.flush()?;
        } else if let Some(relative) = line.strip_prefix("GET ") {
            // `record_answer` is the read HTTP's `GET files/<record>` makes as well:
            // the name is checked once, for both transports.
            let body = match record_answer(&repo, relative, answers) {
                Ok(RecordAnswer::Body(body)) => body,
                Ok(RecordAnswer::Missing) => {
                    writeln!(output, "ERR record not found")?;
                    output.flush()?;
                    continue;
                }
                // The read stopped at the piece that would have taken the answer past what one
                // answer may carry, or past the room this session has: said in the same words
                // HTTP answers with, because the rule is the same one.
                Ok(RecordAnswer::TooLarge) => {
                    write_error(output, &anyhow!(too_large_message()))?;
                    output.flush()?;
                    continue;
                }
                Ok(RecordAnswer::Busy) => {
                    write_error(output, &anyhow!(answer_room_message()))?;
                    output.flush()?;
                    continue;
                }
                // The name is not one a record is stored under: the request's own answer, in
                // the same words HTTP's `400` carries.
                Ok(RecordAnswer::InvalidName) => {
                    write_error(output, &anyhow!(INVALID_RECORD_NAME))?;
                    output.flush()?;
                    continue;
                }
                // Anything else is this server failing to read what the name addresses (a loose
                // file, a pack's index): the same failure HTTP answers `500`, said here and the
                // session goes on serving.
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            writeln!(output, "OK {}", body.as_bytes().len())?;
            output.write_all(body.as_bytes())?;
            output.flush()?;
        } else if let Some(rest) = line.strip_prefix("PUT ") {
            let Some((relative, declared)) = rest.rsplit_once(' ') else {
                writeln!(output, "ERR invalid PUT command")?;
                output.flush()?;
                continue;
            };
            // The payload is read before anything else is decided about it, so the
            // stream stays in step with the client whatever the answer is. What it may
            // declare is what that kind of write carries - a pack is a record set and a
            // record is a file, the same judgement HTTP's `PUT files/<record>` makes
            // ([`Body::of_a_record_write`]).
            let limit = Body::of_a_record_write(relative).limit();
            let bytes = match read_declared(input, declared, limit) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(output, &error)?;
                    return Ok(());
                }
            };
            // The name is judged here, as the read path judges it and as HTTP's
            // `PUT files/<record>` judges it (`valid_record_path`, [`INVALID_RECORD_NAME`]):
            // "this is not a record path" is the request's own answer, not a failure of this
            // server, and it must not be the staging area's defence that says so - that one
            // speaks about staging and is classified as this server failing.
            if !valid_record_path(relative) {
                write_error(output, &anyhow!(INVALID_RECORD_NAME))?;
                output.flush()?;
                continue;
            }
            // Same as the HTTP write path: a record written outside a push
            // session is made reachable by a later refs command, and no guard
            // covers the window between the two.
            let Some(open) = &session else {
                // One rule for both transports, said in this transport's own words: the
                // shared sentence is [`RECORD_WRITES_NEED_A_SESSION`], and what a client of
                // stdio does about it is [`SESSION_HINT`] - HTTP's query parameter is not a
                // request this transport understands.
                writeln!(
                    output,
                    "ERR {RECORD_WRITES_NEED_A_SESSION} ({SESSION_HINT})"
                )?;
                output.flush()?;
                continue;
            };
            let refused = open.stage(relative, &bytes);
            // An upload that passed what one session may stage cannot be published, so its
            // records are given up here - the way a refused write over HTTP gives its session
            // up - instead of holding the disk until the connection ends.
            let past_its_bound = matches!(&refused, Err(error) if error.is::<SessionFull>());
            match refused {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => write_error(output, &error)?,
            }
            if past_its_bound {
                session = None;
            }
            output.flush()?;
        } else if line == "REFSET" {
            // The refs are read to `END` before the maintenance lock is taken: how
            // long a client takes to send them is decided by the client, and the
            // lock is what a collection pass queues on, so the wait cannot be part
            // of the critical section. Only publishing the records and moving the
            // refs - the local work that has to stay together - is: see
            // `Repository::write_guard`.
            let updates = match read_refset(input) {
                Ok(Some(updates)) => updates,
                // The client ended the session before `END`, so its records were
                // never published and there is nothing to make reachable.
                Ok(None) => return Ok(()),
                Err(error) => {
                    // The block was read to its end, so the stream is back in step;
                    // the session is not, and its staging area goes with the
                    // records that will never be published.
                    session = None;
                    write_error(output, &error)?;
                    continue;
                }
            };
            // One `REFSET` is one push: all of the block or none of it, with the
            // records staged before it, through the same commit - and the same branch
            // rule - the HTTP commands and `BUNDLE` take ([`Push::commit`]). Applying
            // the refs one at a time would leave a client whose second ref was refused
            // with a remote that moved its first one and no way to learn which.
            let push = Push::new(session.take(), updates, "SSH ref push", policy.clone());
            match push.commit(&repo) {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(output, &error)?;
                }
            }
            output.flush()?;
        } else {
            writeln!(output, "ERR unknown command: {line}")?;
            output.flush()?;
        }
    }
}

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{HeldBytes, MAX_IN_FLIGHT_ANSWERS};
    use crate::routes::{Answer, Ask, Repositories, answer};
    use crate::session::PushSessions;
    use crate::tests::{a_comment_store_answer, stdio_session, stdio_session_bytes};
    use arche_core::Repository;
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    /// The comment store is one answer on both transports: what stdio writes for `COMMENTS` and for
    /// `COMMENTS <len>` is the table the same rule answers with, framed the way this transport frames
    /// an answer - not a whole table written out because a session happens to build it in memory
    /// anyway.
    #[test]
    fn a_stdio_session_answers_a_comment_store_the_way_the_rule_does() {
        let root = TempDir::new().unwrap();
        let repo = Repository::init(root.path().join("app")).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.comment_add("technical/app", "a comment the store carries")
            .unwrap();
        let table = repo.export_comments().unwrap();

        // `COMMENTS`: this repository's table, after the length that frames it.
        let answered = stdio_session_bytes(
            &root.path().join("app"),
            StdioIdentity::Admin,
            b"COMMENTS\n",
        );
        let (answered_table, declared) = a_comment_store_answer(&answered);
        assert_eq!(
            declared,
            answered_table.len(),
            "the length line does not say how much followed it"
        );
        assert_eq!(
            answered_table,
            table.as_slice(),
            "the session answered something other than the store's own table"
        );

        // `COMMENTS <len>`: the table the store merged it into, under the same rule and the same
        // framing - so both commands that answer with a table answer it the same way.
        // The declared length frames the rest of the stream, so nothing follows the table.
        let mut script = format!("COMMENTS {}\n", table.len()).into_bytes();
        script.extend_from_slice(&table);
        let answered = stdio_session_bytes(&root.path().join("app"), StdioIdentity::Admin, &script);
        let (answered_table, declared) = a_comment_store_answer(&answered);
        assert_eq!(
            declared,
            answered_table.len(),
            "the length line does not say how much followed it"
        );
        assert_eq!(
            answered_table,
            repo.export_comments().unwrap().as_slice(),
            "the session answered something other than the table it merged into"
        );

        // The same table over HTTP: `GET <repo>/comments` answers what the session answered, because
        // the rule is one (`crate::answers::comments_answer`) and both transports reach it - the
        // framing is the only part that differs.
        let repositories = Repositories::new(
            root.path().to_path_buf(),
            Arc::new(PushSessions::with_idle(Duration::from_secs(60))),
            Arc::from([String::from("main")]),
        );
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let Answer::Body(body) = answer(
            &repositories,
            &Ask {
                method: "GET",
                path: "/app/comments",
                body: &[],
                admin: true,
                answers: &room,
            },
        )
        .unwrap() else {
            panic!("HTTP did not answer the comment store with a body");
        };
        assert_eq!(
            body.as_bytes(),
            answered_table,
            "the two transports answered one comment store differently"
        );
    }
    /// Drive one stdio session over the room it has for its answers and the bound one
    /// comment-store answer carries ([`run_stdio_with`]), so a test can fill either. The answers
    /// are bytes: a comment store is a table, not text.
    fn stdio_session_bound_to(
        root: &std::path::Path,
        commands: &[u8],
        answers: &Arc<HeldBytes>,
        comment_answer: usize,
    ) -> Vec<u8> {
        let options = ServerOptions::new(root);
        let mut input = BufReader::new(commands);
        let mut output = Vec::new();
        run_stdio_with(
            &options,
            StdioIdentity::Admin,
            &mut input,
            &mut output,
            answers,
            comment_answer,
        )
        .unwrap();
        output
    }

    /// A comment store travels whole, so the answer to `COMMENTS <len>` is the merged table and
    /// is bounded like one - and a store that cannot be answered is not written for the command,
    /// the way HTTP's `PUT comments` decides it ([`crate::answers::comments_import_with`]).
    /// Writing first meant a table past the bound (and a store only ever grows) was merged on
    /// every attempt and then refused, so every later sync of that repository failed after its
    /// bytes had landed, with no command that could ever succeed.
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

        // A second store with a comment this end does not have: merging it would write.
        let elsewhere = TempDir::new().unwrap();
        let other = Repository::init(elsewhere.path().join("app")).unwrap();
        other.create_technical_system("app").unwrap();
        other.add_all().unwrap();
        other.commit_index("init", true).unwrap();
        other
            .comment_add("technical/app", "a comment only the other store carries")
            .unwrap();
        let incoming = other.export_comments().unwrap();
        let mut script = format!("COMMENTS {}\n", incoming.len()).into_bytes();
        script.extend_from_slice(&incoming);
        script.extend_from_slice(b"SOURCE\n");

        // The session has no room for the answer: one `ERR` line, and nothing written - a
        // `503` is a request a client sends again unchanged.
        let app = root.path().join("app");
        let full = Arc::new(HeldBytes::new(1));
        let answered = String::from_utf8(stdio_session_bound_to(
            &app,
            &script,
            &full,
            MAX_ANSWER_BODY,
        ))
        .unwrap();
        let lines: Vec<&str> = answered.lines().collect();
        assert_eq!(lines.len(), 2, "{answered:?}");
        assert!(
            lines[0].starts_with("ERR ") && lines[0].contains("in flight"),
            "a comment import with no room for its answer was not answered as busy: {answered:?}"
        );
        assert_eq!(
            lines[1], "OK 0",
            "the session did not go on after a refused comment import: {answered:?}"
        );
        assert_eq!(
            repo.export_comments().unwrap(),
            before,
            "a comment import answered 503 was written anyway"
        );

        // The same judgement under a bound a test can fill: this store is already larger than one
        // answer of that size may carry, so it is `413` whatever the command holds - and the store
        // is the one that was here before the command.
        let room = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS));
        let answered = String::from_utf8(stdio_session_bound_to(
            &app,
            &script,
            &room,
            before.len() - 1,
        ))
        .unwrap();
        let lines: Vec<&str> = answered.lines().collect();
        assert_eq!(lines.len(), 2, "{answered:?}");
        assert!(
            lines[0].starts_with("ERR ") && lines[0].contains("larger than"),
            "a comment store past the answer bound was not refused: {answered:?}"
        );
        assert_eq!(
            repo.export_comments().unwrap(),
            before,
            "a comment import that was refused for its size was written anyway"
        );

        // What fits is written and answered, and the room it took is given back when the answer
        // has been written - not kept at the upper bound it was counted at. The command is the
        // last one here, so the answer is the table and its length line and nothing else.
        let mut import_script = format!("COMMENTS {}\n", incoming.len()).into_bytes();
        import_script.extend_from_slice(&incoming);
        let answered = stdio_session_bound_to(&app, &import_script, &room, MAX_ANSWER_BODY);
        let (answered_table, declared) = a_comment_store_answer(&answered);
        assert_eq!(declared, answered_table.len(), "{answered:?}");
        assert_eq!(
            answered_table,
            repo.export_comments().unwrap().as_slice(),
            "the answer to a comment import is not the table that was written"
        );
        let mut whole_room_again = room.watch();
        assert!(
            whole_room_again.count(MAX_IN_FLIGHT_ANSWERS),
            "the room the answer took was not given back"
        );
    }

    /// The comment store is read and merged in the command that asks for it, so a store this server
    /// cannot read is that command's answer - one `ERR` line naming the reason, the way HTTP's `500`
    /// carries it - and not the end of the session with no frame at all.
    #[test]
    fn a_stdio_session_answers_a_comment_store_it_cannot_read() {
        let root = TempDir::new().unwrap();
        let repo = Repository::init(root.path().join("app")).unwrap();
        repo.create_technical_system("app").unwrap();
        // A store this build cannot decode: what a truncated or newer `.arche/comments` looks like.
        fs::write(repo.dir().join("comments"), b"XXXX").unwrap();

        // A table this build cannot read either, declared the way the client declares it: the
        // length frames the rest of the stream, so the merge is the command's answer.
        let incoming = b"CMT1\x09\x00\x00\x00\x00";
        let mut script = format!("COMMENTS\nCOMMENTS {}\n", incoming.len()).into_bytes();
        script.extend_from_slice(incoming);
        script.extend_from_slice(b"SOURCE\n");

        let answered = stdio_session_bytes(&root.path().join("app"), StdioIdentity::Admin, &script);
        let answered = String::from_utf8(answered).unwrap();
        let lines: Vec<&str> = answered.lines().collect();
        assert_eq!(lines.len(), 3, "{answered:?}");
        for (index, line) in lines.iter().take(2).enumerate() {
            assert!(
                line.starts_with("ERR "),
                "the store a command asked about had no answer ({index}): {answered:?}"
            );
        }
        assert_eq!(
            lines[2], "OK 0",
            "the session stopped serving after a store it could not read: {answered:?}"
        );
    }
    /// A stdio session is judged by the branch rule too: Foundry's agents push over SSH,
    /// and that is the transport the server used to leave unjudged, so a client that
    /// presents no admin identity must not be able to move `main` - while a session the
    /// process started as the admin moves the same refs, exactly like a request carrying
    /// the admin token.
    #[test]
    fn a_stdio_session_is_judged_by_the_same_branch_rule() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("init", true).unwrap();
        // A commit on another branch, so the ref update below moves `main` onto a commit
        // the repository can serve: what refuses it is then the branch rule and nothing
        // else.
        repo.branch_create("feature").unwrap();
        repo.checkout("feature", false).unwrap();
        repo.create_technical_system("second").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("second", true).unwrap();
        let tip = repo.ref_hash("refs/heads/feature").unwrap().unwrap();
        // The value the client last saw `main` at: the expectation a push carries.
        let base = repo.ref_hash("refs/heads/main").unwrap().unwrap();
        let refset = format!(
            "REFSET\nmain\t{}\t{}\t1\nEND\n",
            base.to_hex(),
            tip.to_hex()
        );

        let client = stdio_session(temp.path(), StdioIdentity::Client, &refset);
        assert!(
            client.contains("ERR protected branch main may only be moved by the admin"),
            "a client moved a protected branch over stdio: {client:?}"
        );

        let admin = stdio_session(temp.path(), StdioIdentity::Admin, &refset);
        assert_eq!(admin, "OK\n", "the admin was refused: {admin:?}");
        assert_eq!(
            repo.ref_hash("refs/heads/main").unwrap(),
            Some(tip),
            "the admin's push did not move the branch"
        );
    }

    /// A command is one answer, and `PUSH` is a command: what the server tells a client to
    /// send ([`SESSION_HINT`], the tail of the refusal a record write gets outside a session)
    /// opens a session, and the line `PUSH` answers is its own - so the answers of the
    /// commands after it are not read as if one of them belonged to the command before.
    #[test]
    fn a_stdio_session_opens_a_push_with_the_command_it_tells_clients_to_send() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        // A record of this repository, sent back to it: a name and content the push may
        // publish, so what the session staged is readable after the refs command.
        let relative = arche_core::protocol::record_files(repo.dir())
            .unwrap()
            .into_iter()
            .next()
            .expect("the repository wrote no record to send");
        let payload = repo.record_bytes(&relative).unwrap().unwrap();

        // `PUSH`, then a record, its refs and the record read back: the bare command the
        // server names opens the session, and every command gets exactly one answer line -
        // none of them is the answer to a command read one line late.
        let mut script = format!("PUSH\nPUT {relative} {}\n", payload.len()).into_bytes();
        script.extend_from_slice(&payload);
        script.extend_from_slice(b"REFSET\nEND\n");
        script.extend_from_slice(format!("GET {relative}\n").as_bytes());
        let answered = stdio_session_bytes(temp.path(), StdioIdentity::Client, &script);
        let head = format!("OK\nOK\nOK\nOK {}\n", payload.len());
        let seen = String::from_utf8_lossy(&answered[..answered.len().min(80)]).into_owned();
        assert!(
            answered.starts_with(head.as_bytes()),
            "a session opened with the command the server names did not answer it: {seen:?}"
        );
        assert_eq!(
            &answered[head.len()..],
            payload.as_slice(),
            "the record the session staged and read back is not the one it sent"
        );

        // The same command with the name a client may still send: the name is not the
        // session - the server names the area - so the command is accepted the same way.
        let answered = stdio_session(
            temp.path(),
            StdioIdentity::Client,
            "PUSH session-1\nSOURCE\n",
        );
        let lines: Vec<&str> = answered.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "a `PUSH <name>` session did not answer its two commands: {answered:?}"
        );
        assert_eq!(
            lines[0], "OK",
            "`PUSH <name>` was not answered: {answered:?}"
        );
        assert!(
            lines[1].starts_with("OK "),
            "the command after `PUSH <name>` did not get its own answer: {answered:?}"
        );
    }

    /// A session this server cannot open is still one command with one answer: the `ERR`
    /// line belongs to `PUSH`, and the command after it gets the answer of its own command
    /// instead of the one `PUSH` left behind.
    #[test]
    fn a_push_the_server_cannot_open_answers_one_line() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        // A file where the staging areas belong, so opening a session fails the way an
        // unwritable disk would (the same failure `tests/errors.rs` pins for HTTP).
        let incoming = repo.dir().join("incoming");
        let _ = fs::remove_dir_all(&incoming);
        fs::write(&incoming, b"not a directory").unwrap();

        let answered = stdio_session(temp.path(), StdioIdentity::Client, "PUSH\nSOURCE\n");
        let lines: Vec<&str> = answered.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "a failed `PUSH` did not answer one line of its own: {answered:?}"
        );
        assert!(
            lines[0].starts_with("ERR "),
            "a session this server could not open was not answered as its own failure: {answered:?}"
        );
        assert_eq!(
            lines[1], "OK 0",
            "the command after a failed `PUSH` was answered as the `PUSH`'s own: {answered:?}"
        );
    }
}
