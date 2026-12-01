//! Wire-level helpers shared by the Arche client and server.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::hash::CommitHash;
use crate::util::{list_files, write_atomic};

/// Every immutable record file in a repository, relative to its `.arche`
/// directory and sorted.
///
/// These are the files the record trees hold, packs included: what a push bundle
/// reads from a local repository, and what a listing that only has a directory
/// shows. A transfer's record listing is not this one - a pack's name is the hash
/// of the record set it holds, not a name for each of its records, so a client
/// cannot answer "do I have these records" from it; a server lists
/// [`crate::repo::Repository::all_record_files`], which names every record under
/// its own path.
pub fn record_files(dir: &Path) -> Result<Vec<String>> {
    let mut file = Vec::new();
    for name in ["objects", "symbols", "commits", "packs"] {
        for path in list_files(&dir.join(name))? {
            let relative = path
                .strip_prefix(dir)
                .context("record path is outside repository")?;
            file.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    file.sort();
    Ok(file)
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

/// Body of the `404` a branch-scoped record listing answers when the repository
/// has no such branch.
///
/// "The branch is not here" is an answer, not a server failure, and it has to be
/// told apart from a server that does not know the branch-scoped request at all:
/// treating any failed listing as "an older server, ask for everything" turns a
/// `pull` of a branch that was never pushed into a transfer of the whole
/// repository. A protocol-level string is what both ends can agree on.
pub const BRANCH_NOT_FOUND: &str = "branch not found";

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

pub fn read_ref_file(base: &Path, name: &str) -> Result<CommitHash> {
    if !valid_ref_name(name) {
        bail!("refusing to read ref {name}: not a ref path");
    }
    let text = fs::read_to_string(base.join(name))?;
    CommitHash::from_hex(text.trim())
}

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

fn collect_refs(root: &Path, dir: &Path, refs: &mut Vec<(String, CommitHash)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_refs(root, &path, refs)?;
            continue;
        }
        let name = path
            .strip_prefix(root)
            .context("ref path is outside refs root")?
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path)?;
        refs.push((name, CommitHash::from_hex(text.trim())?));
    }
    Ok(())
}

pub fn local_refs(base: &Path) -> Result<Vec<(String, CommitHash)>> {
    refs_under(base, "refs/heads")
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
}
