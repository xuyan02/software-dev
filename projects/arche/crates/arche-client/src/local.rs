//! What a transfer does to a local repository: copy its record trees, publish the packs
//! of the other end in this one's format, and pack what arrived again.
//!
//! It is also the one owner of a *same-host* transfer ([`LocalCopy`]): a `clone`, a `fetch`
//! and a `push` whose remote is a path on this machine carry the records without a
//! transport, and what they share - the lock order, the copy that takes each record the way
//! a transport takes it, and which side of the transfer the maintenance lock belongs to -
//! is here rather than written once per entry point. The entry points keep what is theirs:
//! which refs their direction points, and which way the comments are merged.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use arche_core::pack::PackKind;
use arche_core::repo::WriteGuard;
use arche_core::util::FileLock;
use arche_core::{Hash32, Repository};

/// One same-host transfer: the other end opened, its records moved into this repository
/// (or this one's into it), and the locks that make that one step held until the refs that
/// name them have moved.
///
/// The lock order is the one every transport takes them in: the remote-refs lock of the
/// repository the copy is for is taken first and its record guard second. Taking them the
/// other way round made a local transfer and a network transfer on the same repository wait
/// for each other forever - neither lock has a timeout.
///
/// The copy is [`copy_record_trees`], which takes every record through
/// `Repository::adopt_record` rather than copying bytes; the guard held here is what makes
/// all of them one recorded change, so a listing computed before the transfer does not stay
/// the answer for it.
pub(crate) struct LocalCopy {
    /// The other end, opened on the path the repository's remote names.
    remote: Repository,
    /// The shared side of the maintenance lock of the repository the records were copied
    /// into, held from before the copy until the refs that make them reachable have moved:
    /// a collection pass must not run with the records in place and the refs pointing
    /// elsewhere.
    _records: WriteGuard,
    /// The remote-refs lock, for the read direction: it covers "read the other end's branch
    /// set, then point and prune from it", so a transfer cannot write back a listing another
    /// transfer has since moved.
    _remotes: Option<FileLock>,
}

impl LocalCopy {
    /// The read direction: everything `remote` holds, copied into `repo`.
    ///
    /// The remote-refs lock is taken before the copy, so the refs the caller points from the
    /// other end's branch set are chosen from a listing no other transfer can move in
    /// between.
    pub(crate) fn reading(repo: &Repository, remote: Repository) -> Result<Self> {
        let remotes = repo.lock_remote_refs()?;
        let records = repo.write_guard()?;
        copy_record_trees(&remote, repo)?;
        Ok(Self {
            remote,
            _records: records,
            _remotes: Some(remotes),
        })
    }

    /// The write direction: everything `repo` holds, copied into `remote`.
    ///
    /// The guard is the other end's, because the other end is what the records arrive in;
    /// the ref a push moves is written through [`Repository::update_ref_checked`], which
    /// takes the locks of that side itself.
    pub(crate) fn writing(repo: &Repository, remote: Repository) -> Result<Self> {
        let records = remote.write_guard()?;
        copy_record_trees(repo, &remote)?;
        Ok(Self {
            remote,
            _records: records,
            _remotes: None,
        })
    }

    /// The other end, for the refs this direction points and for the URL it carries.
    pub(crate) fn remote(&self) -> &Repository {
        &self.remote
    }

    /// Give the locks back, after merging the other end's comments into `repo`: a comment
    /// both ends have keeps the state written last, so a local `resolve` or `clear` this
    /// workspace has not pushed yet is not reverted by the fetch.
    ///
    /// The other end is returned so a caller that still has work on it - a push repacks what
    /// the other end just took - can finish that after the locks are back.
    pub(crate) fn finish_reading(self, repo: &Repository) -> Result<Repository> {
        let Self {
            remote,
            _records,
            _remotes,
        } = self;
        // Given back in the reverse order they were taken in, so the order every other path
        // takes them in is the only one in force.
        drop(_records);
        drop(_remotes);
        repo.import_comments(&remote.export_comments()?, true)?;
        Ok(remote)
    }

    /// Give the locks back, after the write direction's comment exchange: the other end
    /// merges this repository's store into its own and this one installs the answer (the ids
    /// in it are the other end's), so a comment written here while the push was in flight is
    /// not lost.
    pub(crate) fn finish_writing(self, repo: &Repository) -> Result<Repository> {
        let Self {
            remote,
            _records,
            _remotes,
        } = self;
        drop(_records);
        drop(_remotes);
        let merged = remote.import_comments(&repo.export_comments()?, false)?;
        repo.import_comments(&merged, true)?;
        Ok(remote)
    }
}

/// Put the records a transfer moved into packs, and say so if that fails.
///
/// What arrived is loose, and this is what makes it a pack: the records are published
/// as a pack of their own, so the cost is what the transfer carried rather than what
/// the repository holds ([`Repository::pack_arrivals`]).
pub(crate) fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.pack_arrivals() {
        eprintln!("arche: repack after {context} failed: {error:#}");
    }
}

/// Copy the record trees of `from` into `to`, with the packs published rather than copied.
///
/// A record is stored under the hash of what it holds, so the file of an object, symbol or
/// commit at the same relative path is what the other end has - but only once that file is
/// the record its name spells. A file under a record's name is not the record: a writer
/// killed halfway, a copy interrupted, a file an older version wrote can all leave bytes
/// that name a record they are not. So each record is taken the way a transport takes one
/// over the network ([`Repository::adopt_record`]) rather than copied for being absent: a
/// record that cannot be served where it stands is repaired by the copy that arrived, and
/// bytes the name does not describe are refused instead of being carried into `to` and
/// handed on.
///
/// A pack is not copied at all: its format belongs to the repository that holds it, so a
/// pack copied byte for byte from a repository prepared the other way (one holding v1 packs
/// for a server that cannot read the v2 one) would be a record `to` cannot serve, while the
/// transfer reports success. Packs therefore go through the publication a transport's
/// arrival goes through ([`Repository::publish_packs_of`]), which stores each record set
/// under the name it earns and writes it in the format `to` holds.
///
/// Both halves write through the record set's operation ([`arche_core::records`]), so the
/// change this copy makes is recorded by the writes themselves, once for the whole copy:
/// the caller holds `to`'s [`Repository::write_guard`] across it, and it has nothing to
/// announce afterwards - as a transport's arrival does not.
pub(crate) fn copy_record_trees(from: &Repository, to: &Repository) -> Result<()> {
    for (tree, kind) in [
        ("objects", PackKind::Object),
        ("symbols", PackKind::Symbol),
        ("commits", PackKind::Commit),
    ] {
        copy_tree(&from.dir().join(tree), &to.dir().join(tree), kind, to)?;
    }
    to.publish_packs_of(from)?;
    Ok(())
}

/// How deep a record tree may be: [`arche_core::util::fanout_path`] puts a record under
/// `root/<first two hex>/<next two hex>/<hash>`, and nothing else belongs in these trees.
const RECORD_TREE_DEPTH: u8 = 2;

/// Copy the records of one record tree, taking each one the way a transport takes it.
///
/// The trees are the other end's, so what they hold is not this repository's to trust: a
/// file under a name that is not a record is refused rather than carried over (the record
/// trees hold records and nothing else), a symbolic link is refused instead of followed (a
/// link named `objects/leak` would otherwise copy whatever it names into `into`), and the
/// recursion is bounded by [`RECORD_TREE_DEPTH`] so a deep tree cannot abort the process.
fn copy_tree(from: &Path, to: &Path, kind: PackKind, into: &Repository) -> Result<()> {
    copy_tree_at(from, to, kind, into, 0)
}

fn copy_tree_at(
    from: &Path,
    to: &Path,
    kind: PackKind,
    into: &Repository,
    depth: u8,
) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if depth > RECORD_TREE_DEPTH {
        bail!(
            "{} is deeper than a record tree ({} levels)",
            from.display(),
            RECORD_TREE_DEPTH
        );
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let file_type = entry.file_type()?;
        // `file_type` does not follow a link, and a record tree has no links in it: one
        // that arrives with the tree names something outside it.
        if file_type.is_symlink() {
            bail!(
                "{} is a symbolic link, and a record tree holds records",
                source.display()
            );
        }
        if file_type.is_dir() {
            copy_tree_at(&source, &target, kind, into, depth + 1)?;
            continue;
        }
        let file_name = entry.file_name();
        let hash = file_name
            .to_str()
            .and_then(|name| Hash32::from_hex(name).ok());
        let Some(hash) = hash else {
            // A file in a record tree that is not named after a hash is not a record:
            // there is nothing this repository could serve it as, so it is refused instead
            // of being carried into `to` and handed on to the next repository.
            bail!(
                "{} is not named after a record hash, and a record tree holds records",
                source.display()
            );
        };
        let bytes = fs::read(&source).with_context(|| format!("read {}", source.display()))?;
        into.adopt_record(kind, hash, &bytes)
            .with_context(|| format!("take the record {}", source.display()))?;
    }
    Ok(())
}
