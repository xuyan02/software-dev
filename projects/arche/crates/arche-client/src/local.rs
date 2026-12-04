//! What a transfer does to a local repository: copy its record trees, publish the packs
//! of the other end in this one's format, and pack what arrived again.

use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use arche_core::pack::PackKind;
use arche_core::{Hash32, Repository};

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
