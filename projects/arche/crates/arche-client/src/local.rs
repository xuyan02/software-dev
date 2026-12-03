//! What a transfer does to a local repository: copy its record trees, publish the packs
//! of the other end in this one's format, and pack what arrived again.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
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

/// Copy the records of one record tree, taking each one the way a transport takes it.
fn copy_tree(from: &Path, to: &Path, kind: PackKind, into: &Repository) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&source, &target, kind, into)?;
            continue;
        }
        let file_name = entry.file_name();
        let hash = file_name
            .to_str()
            .and_then(|name| Hash32::from_hex(name).ok());
        let Some(hash) = hash else {
            // A file in a record tree that is not named after a hash is not a record, and
            // nothing can be said about its content: it is copied as it stands, the way the
            // trees were copied before a record had a judgement of its own.
            if !target.exists() {
                fs::copy(&source, &target).with_context(|| {
                    format!("copy {} to {}", source.display(), target.display())
                })?;
            }
            continue;
        };
        let bytes = fs::read(&source).with_context(|| format!("read {}", source.display()))?;
        into.adopt_record(kind, hash, &bytes)
            .with_context(|| format!("take the record {}", source.display()))?;
    }
    Ok(())
}
