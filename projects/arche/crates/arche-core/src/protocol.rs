//! Wire-level helpers shared by the Arche client and server.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::hash::CommitHash;
use crate::util::{list_files, write_atomic};

/// Every immutable record file in a repository, relative to its `.arche`
/// directory and sorted.
///
/// These are the files the record trees hold, packs included: what is on disk, not what
/// can be served. A transfer's record listing is not this one - a pack's name is the hash
/// of the record set it holds, not a name for each of its records, so a client cannot
/// answer "do I have these records" from it; a server lists
/// [`crate::repo::Repository::all_record_listing`], which names every record under its
/// own path. A push is not this one either: what a push sends is named records, read by name
/// as it goes, so a record inside a pack costs its own bytes rather than a decode of the
/// pack it lives in.
pub fn record_files(dir: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for name in ["objects", "symbols", "commits", "packs"] {
        for path in list_files(&dir.join(name))? {
            let relative = path
                .strip_prefix(dir)
                .context("record path is outside repository")?;
            files.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    files.sort();
    Ok(files)
}

/// Only object, symbol, commit and pack records may cross the wire.
pub fn valid_record_path(relative: &str) -> bool {
    !relative.contains("..")
        && (relative.starts_with("objects/")
            || relative.starts_with("symbols/")
            || relative.starts_with("commits/")
            || relative.starts_with("packs/"))
}

/// Whether `name` may be used as a branch name.
///
/// A branch name is both a path segment (`refs/heads/{name}`) and a value that
/// crosses the wire, so it is checked where a name is accepted - a checkout, a
/// clone argument, a branch the other end listed or pushed - and not only where
/// it is turned into a path.
pub fn validate_branch_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains("..")
        || name.contains('\\')
        || name.chars().any(char::is_whitespace)
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        bail!("invalid branch name {name}");
    }
    Ok(())
}

/// Whether `name` may be used as the name of a repository under a serve root.
///
/// A repository name is one directory under the server root, and - for the server that
/// lists its repositories - one line of a newline-separated list. It arrives as a query
/// parameter or as one segment of a request path, and both are decoded before this
/// judgement ([`decode_query_value`]), so it is checked where it stops being text and
/// becomes those two things: an empty name or `.` is the serve root itself, `/` or `..`
/// leaves that directory, and a line break (or any other control character, or a
/// backslash, which is a separator on some filesystems) makes one name into two lines of
/// the list or into a directory no shell can name.
///
/// What is judged is the name, not the way a request happened to spell it. A name a shell
/// can give a directory is therefore a name this server both creates and addresses: a
/// space, a `?`, a `#` or a character outside ASCII travels as `%20`, `%3F`, `%23` and its
/// UTF-8 bytes, and the segment a request names it in is decoded before it is judged - so
/// `GET /<name>/refs` reads the repository `POST /repos?name=` created and not one whose
/// name is a prefix of it. Refusing the characters a path cannot carry instead would put
/// those names out of reach of the query parameter that accepts them, which is the
/// disagreement this rule exists to prevent.
///
/// What a request carries is UTF-8, so a directory whose name is not UTF-8 is not a name
/// this rule can judge and not one any request addresses: [`decode_query_value`] answers
/// `None` for a segment that is not UTF-8, and replacing those bytes to judge them would
/// judge a different name. The server's repository listing therefore leaves such a
/// directory out rather than naming it after the replacement.
pub fn validate_repository_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        bail!("invalid repository name {name:?}");
    }
    Ok(())
}

/// Percent-encode `value` so it can travel as one query component.
///
/// A branch name is a path segment and a query value at once: `&`, `=`, `#` and
/// `%` are all legal in a name - [`validate_branch_name`] does not refuse them -
/// and all mean something in a URL. Concatenating such a name into `?branch=` asks
/// about a different branch, drops the parameters after it, or is sent as a
/// fragment the server never sees; the answer is then wrong without being an
/// error. The end that builds a request encodes here, the end that reads one
/// decodes with [`decode_query_value`], so what crosses the wire is never the bare
/// name.
pub fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// Decode one query component that [`encode_query_value`] produced.
///
/// `None` when the component is not valid percent-encoding - a `%` without two hex
/// digits after it, or bytes that are not UTF-8 - so a malformed request is
/// refused instead of being read as some other value.
pub fn decode_query_value(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        if *byte == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            decoded.push(high << 4 | low);
            index += 3;
        } else {
            decoded.push(*byte);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Body of the `404` a branch-scoped record listing answers when the repository
/// has no such branch.
///
/// "The branch is not here" is an answer, not a server failure, and it has to be
/// told apart from a server that does not know the branch-scoped request at all:
/// treating any failed listing as "an older server, ask for everything" turns a
/// `pull` of a branch that was never pushed into a transfer of the whole
/// repository. A protocol-level string is what both ends can agree on.
pub const BRANCH_NOT_FOUND: &str = "branch not found";

/// Most ref updates one push may carry, however it framed them.
///
/// A push arrives either as ref lines - HTTP `PUT refs`, stdio `REFSET` - or as the ref commands of
/// a bundle (`POST /<repo>/push`, stdio `BUNDLE`), and both are the same rule: every ref costs the
/// receiving side a walk of the history it brings and of the snapshot records that history names,
/// all of it under `refs.lock`, so how many refs one push may move is one number for both framings
/// and it lives here, where the decoder of a bundle and the reading of ref lines can be held to the
/// same one. A count the sender chooses is never a capacity the receiver allocates for.
pub const MAX_REF_UPDATES: usize = 4096;

/// Most bytes one page of a record listing carries.
///
/// A listing names every record the remote can serve, so how many names it holds
/// belongs to the remote's repository and not to this end's choice: a clone of a
/// big repository lists more names than a small one, and there is no count that is
/// right for both - any fixed count is either a limit on the repositories a server
/// may hold or a body the client has to hold whole. A page is what the two ends
/// exchange instead: the client asks for the names after a cursor, the server
/// answers with as many as fit in this budget, and the client fetches the records
/// of that page before asking for the next one.
///
/// The budget applies to the names only; the marker line that says whether the
/// listing goes on ([`listing_page`]) is a few bytes past it.
///
/// A page bounds one answer, not the work behind it: the listing a page is cut from
/// is computed once per repository version and shared by every page of it
/// ([`crate::listing`]), so reading `n` pages of one listing costs one walk of the
/// repository and `n` slices - not `n` walks. Cutting a freshly computed listing per
/// page would make a transfer cost "pages × records", and the number of pages grows
/// with the repository, which is what paging exists to avoid.
///
/// A slice is one too: it starts where its cursor is
/// ([`crate::listing::RecordListing::iter_after`]) instead of at the front of the
/// names, so page `k` does not cost the names before it either - which would bring the
/// same pages × records back through the slicing side.
pub const LISTING_PAGE_BYTES: usize = 4 * 1024 * 1024;

/// The marker line that ends a page whose listing goes on; the cursor follows.
const LISTING_MORE: &str = "MORE ";

/// The marker line that ends the last page of a listing.
const LISTING_END: &str = "END";

/// One page of a record listing: the names after `after`, with the marker that
/// says whether the listing goes on.
///
/// `names` is the listing as the serving side holds it, in the order it sorts
/// them, so a cursor always names a place in that order. The second value is that
/// cursor: the last name of this page when more names follow, `None` on the last
/// page. A page always carries at least one name, so the cursor moves even when a
/// single name is longer than the budget.
///
/// Everything before `after` is skipped one name at a time, so a caller whose listing
/// can place the cursor by bisection hands the names that follow it
/// ([`crate::listing::RecordListing::iter_after`]) instead of the whole listing: what
/// this walk skips should be the last page, not the pages before this one.
pub fn listing_page<'a>(
    names: impl IntoIterator<Item = &'a str>,
    after: Option<&str>,
    budget: usize,
) -> (String, Option<String>) {
    let mut body = String::new();
    let mut last: Option<String> = None;
    let mut more = false;
    for name in names {
        if let Some(after) = after
            && name <= after
        {
            continue;
        }
        if !body.is_empty() && body.len() + name.len() + 1 > budget {
            more = true;
            break;
        }
        last = Some(name.to_owned());
        body.push_str(name);
        body.push('\n');
    }
    match last {
        Some(last) if more => {
            body.push_str(LISTING_MORE);
            body.push_str(&last);
            body.push('\n');
            (body, Some(last))
        }
        _ => {
            body.push_str(LISTING_END);
            body.push('\n');
            (body, None)
        }
    }
}

/// Where the listing a body carries goes on, and `None` on its last page.
///
/// A body that ends with neither marker is a whole listing, which is what a server
/// that does not page answers: there is no next page to ask for, and the names of
/// the body are all of them.
pub fn listing_cursor(body: &str) -> Option<String> {
    let last = body.lines().last()?;
    if last == LISTING_END {
        return None;
    }
    last.strip_prefix(LISTING_MORE).map(str::to_owned)
}

/// Whether `name` is a path inside the refs tree.
///
/// A ref name is built out of a name the other end sent -
/// `refs/heads/{branch}` from a push, `refs/remotes/origin/{branch}` from a
/// listing - and [`Path::join`] keeps `..`, so `refs/heads/../../HEAD` is
/// `.arche/HEAD`: a ref write with such a name overwrites a table or `config`,
/// and a read returns it. Both ref access paths check this, so the refusal does
/// not depend on which caller built the name.
pub fn valid_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.contains('\\')
        && !name.contains('\0')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

pub fn write_ref_file(base: &Path, name: &str, hash: CommitHash) -> Result<()> {
    if !valid_ref_name(name) {
        bail!("refusing to write ref {name}: not a ref path");
    }
    let path = base.join(name);
    write_atomic(
        &path,
        format!("{}\n", hash.to_hex()).as_bytes(),
        &tmp_dir(base),
    )
}

/// Point `HEAD` at the text it holds (`ref: refs/heads/<branch>`).
///
/// `HEAD` is published the same way as a ref: a process killed or a disk that
/// fails mid-write leaves the previous `HEAD` in place. A truncated `HEAD` is
/// not recoverable from anything else in the repository, and
/// [`crate::repo::Repository::current_branch`] - which every branch-relative
/// command goes through - fails on it, so there is no state to fall back to.
pub fn write_head_file(base: &Path, text: &str) -> Result<()> {
    write_atomic(&base.join("HEAD"), text.as_bytes(), &tmp_dir(base))
}

/// Where a whole-file publish stages its temporary file.
///
/// A single directory below `.arche` and not next to the target: a temporary
/// name beside `refs/heads/<branch>` would be read as a ref of its own, and one
/// beside a pack as a pack.
fn tmp_dir(base: &Path) -> PathBuf {
    base.join("tmp")
}

/// The commit a ref names, or `None` when this repository has no such ref.
///
/// One read, and "there is no such ref" for a file that is not there: a look
/// followed by a read is two answers about two moments, and a ref another client
/// deletes between them - Foundry deletes a branch after every merge - would turn
/// the second one into a failed read. [`refs_under`] makes the same judgement for
/// a ref that goes away while a listing walks the tree; this is the single-ref
/// form of it, so a caller reads a ref once and gets an answer either way.
pub fn read_ref_file_if_present(base: &Path, name: &str) -> Result<Option<CommitHash>> {
    if !valid_ref_name(name) {
        bail!("refusing to read ref {name}: not a ref path");
    }
    let text = match fs::read_to_string(base.join(name)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read ref {name}")),
    };
    Ok(Some(CommitHash::from_hex(text.trim())?))
}

/// The commit the ref `name` of `base` points at.
///
/// The file is read and its text parsed as a hex commit id, so a ref written by another end
/// is checked before it is a tip. A ref that is not there, and a ref whose text is not a
/// commit id, are both errors: a caller that judges tips cannot use either
/// ([`refs_under`] is the walk over a tree of them, with the same judgement).
pub fn read_ref_file(base: &Path, name: &str) -> Result<CommitHash> {
    read_ref_file_if_present(base, name)?
        .with_context(|| format!("ref {name} is not in this repository"))
}

/// Every ref under `base/relative`, by name and tip, sorted by name.
///
/// Each ref file is read: what a caller of this judges is the tip a ref names, so a file
/// that cannot be read and a file whose text is not a commit id are errors rather than
/// entries left out - a listing over these refs has to answer for every branch
/// ([`served_branch_tips`] is the walk that skips what it cannot read instead).
/// A missing `base/relative` names no refs, which is not an error.
pub fn refs_under(base: &Path, relative: &str) -> Result<Vec<(String, CommitHash)>> {
    let mut refs = Vec::new();
    let root = base.join(relative);
    if !root.is_dir() {
        return Ok(refs);
    }
    collect_refs(&root, &root, &mut refs)?;
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(refs)
}

/// The names of the refs under `base/relative`, without reading what they point at.
///
/// A caller that only has to know which refs exist - a transfer pruning the
/// remote-tracking refs of branches the remote no longer names - does not need one file read
/// per ref: the directory entries are the answer. [`refs_under`] reads every ref because a
/// caller of it judges tips; this is the same walk with that step left out, so the two
/// cannot disagree about which names a ref tree has.
pub fn ref_names_under(base: &Path, relative: &str) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let root = base.join(relative);
    if !root.is_dir() {
        return Ok(names);
    }
    collect_ref_names(&root, &root, &mut names)?;
    names.sort();
    Ok(names)
}

fn collect_ref_names(root: &Path, dir: &Path, names: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if kind.is_dir() {
            collect_ref_names(root, &path, names)?;
            continue;
        }
        names.push(
            path.strip_prefix(root)
                .context("ref path is outside refs root")?
                .to_string_lossy()
                .replace('\\', "/"),
        );
    }
    Ok(())
}

fn collect_refs(root: &Path, dir: &Path, refs: &mut Vec<(String, CommitHash)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if kind.is_dir() {
            collect_refs(root, &path, refs)?;
            continue;
        }
        let name = path
            .strip_prefix(root)
            .context("ref path is outside refs root")?
            .to_string_lossy()
            .replace('\\', "/");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        match CommitHash::from_hex(text.trim()) {
            Ok(hash) => refs.push((name, hash)),
            // The file was being removed or replaced while it was read: what is
            // left is not a ref this listing can report.
            Err(error) if !path.is_file() => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
        }
    }
    Ok(())
}

/// The branches of `base`: [`refs_under`] over `refs/heads`.
///
/// What is read, and what a bad ref means, is that walk's: every ref file is read, and one
/// that cannot be read or does not name a commit fails the whole listing. [`served_branch_tips`]
/// is the deliberately weaker walk, for the caller that only ends a history walk.
pub fn local_refs(base: &Path) -> Result<Vec<(String, CommitHash)>> {
    refs_under(base, "refs/heads")
}

/// The tips of the branches this repository serves, leaving out the refs it cannot read.
///
/// The tree is the one [`local_refs`] reads, and what differs is what a file it cannot
/// read means. A listing answers for every branch and has to be one answer, so a ref file
/// that does not name a commit refuses it ([`refs_under`]). The set of commits a
/// repository already serves
/// ([`crate::object::repo::Repository::served_commits`]) only *ends* a walk: a branch left
/// out of it makes that walk read more of this repository's history and never less. A
/// leftover in that tree - an older version wrote a ref in place, and a writer killed
/// inside that write leaves a file that names no commit - must therefore not become the
/// reason no branch can be created here again, which is what reading the whole `refs` tree
/// strictly did.
pub fn served_branch_tips(base: &Path) -> Vec<CommitHash> {
    let mut tips = Vec::new();
    collect_tips(&base.join("refs/heads"), &mut tips);
    tips
}

/// Every commit a ref under `dir` names, skipping whatever cannot be read as a ref.
fn collect_tips(dir: &Path, tips: &mut Vec<CommitHash>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            collect_tips(&path, tips);
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(hash) = CommitHash::from_hex(text.trim())
        {
            tips.push(hash);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ref_names_must_stay_inside_the_refs_tree() {
        assert!(valid_ref_name("refs/heads/main"));
        assert!(valid_ref_name("refs/remotes/origin/feature/x"));
        assert!(!valid_ref_name("refs/heads/../../HEAD"));
        assert!(!valid_ref_name("refs/heads/../config"));
        assert!(!valid_ref_name("refs/heads/./main"));
        assert!(!valid_ref_name("/etc/passwd"));
        assert!(!valid_ref_name("refs/heads/a\\b"));
        assert!(!valid_ref_name("refs//heads/main"));
        assert!(!valid_ref_name("HEAD"));
    }

    /// The name of a ref becomes a path under `.arche`, so a name that leaves
    /// the refs tree reaches a table or `config` instead of a ref. Both the write
    /// and the read side refuse it themselves, whatever the caller built.
    #[test]
    fn a_ref_name_that_leaves_the_refs_tree_is_refused() {
        let temp = TempDir::new().unwrap();
        let head = temp.path().join("HEAD");
        fs::write(&head, "ref: refs/heads/main\n").unwrap();

        let error = write_ref_file(temp.path(), "refs/heads/../../HEAD", CommitHash::ZERO)
            .expect_err("traversal through the refs tree");
        assert!(format!("{error:#}").contains("not a ref path"));
        assert_eq!(
            fs::read_to_string(&head).unwrap(),
            "ref: refs/heads/main\n",
            "a ref name wrote HEAD"
        );

        assert!(read_ref_file(temp.path(), "refs/heads/../../HEAD").is_err());
        assert!(read_ref_file(temp.path(), "HEAD").is_err());
    }

    /// A ref is published whole: a write that cannot finish leaves the previous
    /// value readable instead of a truncated file that every command reading the
    /// ref fails on.
    #[test]
    fn a_failed_ref_write_leaves_the_previous_value() {
        let temp = TempDir::new().unwrap();
        let old = CommitHash::from_hex(&"ab".repeat(32)).unwrap();
        let new = CommitHash::from_hex(&"cd".repeat(32)).unwrap();
        write_ref_file(temp.path(), "refs/heads/main", old).unwrap();
        // The temporary area a publish stages its file in is unusable, so the
        // rename cannot happen.
        fs::remove_dir_all(temp.path().join("tmp")).unwrap();
        fs::write(temp.path().join("tmp"), b"not a directory").unwrap();

        write_ref_file(temp.path(), "refs/heads/main", new)
            .expect_err("a ref was published without a temporary area");

        assert_eq!(
            read_ref_file(temp.path(), "refs/heads/main").unwrap(),
            old,
            "a failed ref write changed the ref in place"
        );
    }

    /// A listing is answered one page at a time, and the page names where the next
    /// one starts: a page that carried a fixed count instead would either bound
    /// the repositories a server may hold or the answer a client has to hold.
    #[test]
    fn a_listing_is_answered_in_pages_that_name_where_the_next_one_starts() {
        let names = ["objects/aa/bb/1", "objects/cc/dd/2", "symbols/ee/ff/3"];
        // One name per page, so the listing takes three of them.
        let budget = "objects/aa/bb/1\n".len();

        let (first, next) = listing_page(names, None, budget);
        assert_eq!(first, "objects/aa/bb/1\nMORE objects/aa/bb/1\n");
        assert_eq!(next.as_deref(), Some("objects/aa/bb/1"));

        let (second, next) = listing_page(names, next.as_deref(), budget);
        assert_eq!(second, "objects/cc/dd/2\nMORE objects/cc/dd/2\n");
        assert_eq!(next.as_deref(), Some("objects/cc/dd/2"));

        let (last, next) = listing_page(names, next.as_deref(), budget);
        assert_eq!(last, "symbols/ee/ff/3\nEND\n");
        assert_eq!(next, None, "a page past the last name named another page");

        // The pages together are the listing, in the order it was handed over.
        let mut all = String::new();
        for page in [first, second, last] {
            all.push_str(&page);
        }
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let (body, next) = listing_page(names, cursor.as_deref(), budget);
            let page_cursor = listing_cursor(&body);
            for line in body.lines() {
                if line.starts_with("MORE ") || line == "END" {
                    continue;
                }
                seen.push(line.to_owned());
            }
            cursor = page_cursor;
            if cursor.is_none() || next.is_none() {
                break;
            }
        }
        assert_eq!(seen, names, "the pages did not name every record once");
    }

    /// A name longer than the whole budget still moves the cursor: a page never
    /// answers with no names, so a listing cannot answer with the same cursor
    /// forever.
    #[test]
    fn a_page_carries_at_least_one_name_even_over_its_budget() {
        let names = ["symbols/aa/bb/long", "symbols/cc/dd/next"];
        let (first, next) = listing_page(names, None, 1);
        assert_eq!(first, "symbols/aa/bb/long\nMORE symbols/aa/bb/long\n");
        assert_eq!(next.as_deref(), Some("symbols/aa/bb/long"));
    }

    /// A body that ends with neither marker is a whole listing, which is what a
    /// server that does not page answers.
    #[test]
    fn a_listing_without_a_marker_is_the_last_page() {
        assert_eq!(listing_cursor("objects/aa/bb/1\n"), None);
        assert_eq!(
            listing_cursor("objects/aa/bb/1\nEND\n"),
            None,
            "the end of a listing named a next page"
        );
    }

    /// A repository name is one path segment and one line of a listing at once, so the
    /// names that are neither are refused: the serve root itself (empty, `.`), a path out
    /// of it (`/`, `..`, a backslash on the filesystems that take one for a separator) and
    /// anything that would be read as two lines (a control character, a newline above
    /// all). Everything a shell can name is still a repository.
    #[test]
    fn repository_names_are_one_path_segment_and_one_line() {
        for name in ["project", "a b", "project-2", "用户", "a.b"] {
            assert!(
                validate_repository_name(name).is_ok(),
                "{name:?} was refused as a repository name"
            );
        }
        for name in [
            "", ".", "..", "../x", "a/b", "a\\b", "a\nb", "a\rb", "a\u{0}b",
        ] {
            assert!(
                validate_repository_name(name).is_err(),
                "{name:?} was accepted as a repository name"
            );
        }
    }

    #[test]
    fn branch_names_follow_the_shape_of_a_ref_segment() {
        assert!(validate_branch_name("main").is_ok());
        assert!(validate_branch_name("feature/x").is_ok());
        for name in [
            "",
            "-main",
            "/main",
            "main/",
            "a..b",
            "../main",
            "main/../x",
            "a\\b",
            "a b",
        ] {
            assert!(
                validate_branch_name(name).is_err(),
                "{name:?} was accepted as a branch name"
            );
        }
    }

    /// A ref is one read, and a file that is not there is "there is no such ref".
    /// A look followed by a read would be two answers about two moments, and the
    /// refs tree is exactly where another client deletes a branch (Foundry does it
    /// after every merge).
    #[test]
    fn a_ref_that_is_not_there_is_answered_as_no_ref() {
        let temp = TempDir::new().unwrap();
        let hash = CommitHash::from_hex(&"ab".repeat(32)).unwrap();

        assert_eq!(
            read_ref_file_if_present(temp.path(), "refs/heads/main").unwrap(),
            None
        );
        write_ref_file(temp.path(), "refs/heads/main", hash).unwrap();
        assert_eq!(
            read_ref_file_if_present(temp.path(), "refs/heads/main").unwrap(),
            Some(hash)
        );
        fs::remove_file(temp.path().join("refs/heads/main")).unwrap();
        assert_eq!(
            read_ref_file_if_present(temp.path(), "refs/heads/main").unwrap(),
            None,
            "a ref file that went away was reported as a failed read"
        );
        // The name is still checked, and the ref-reading entry point still says
        // which ref it could not read.
        assert!(read_ref_file_if_present(temp.path(), "refs/heads/../../HEAD").is_err());
        let error = read_ref_file(temp.path(), "refs/heads/main").expect_err("a ref that is gone");
        assert!(format!("{error:#}").contains("refs/heads/main"));
    }

    /// A branch name travels as a query value, and `&`, `=`, `#` and `%` are legal
    /// in a name while meaning something else in a URL: the value is encoded by the
    /// end that builds the request and decoded by the end that reads it, so a name
    /// never asks about another branch and never drops the parameters after it.
    #[test]
    fn a_query_value_that_holds_a_branch_name_survives_the_wire() {
        for name in ["main", "feature/x", "a&b", "a=b", "feat#x", "100%", "a+b"] {
            let encoded = encode_query_value(name);
            assert!(
                !encoded.contains(['&', '=', '#', '+']),
                "{name:?} was encoded as {encoded:?}"
            );
            assert_eq!(
                decode_query_value(&encoded).as_deref(),
                Some(name),
                "{name:?} did not survive the wire as {encoded:?}"
            );
        }
        assert_eq!(decode_query_value("a%2"), None);
        assert_eq!(decode_query_value("a%zz"), None);
        assert_eq!(decode_query_value("%ff"), None, "not UTF-8");
    }
}
