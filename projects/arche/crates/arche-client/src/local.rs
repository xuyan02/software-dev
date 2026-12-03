//! What a transfer does to a local repository: copy its record trees, publish the packs
//! of the other end in this one's format, pack what arrived again, and ask it whether it
//! already holds a record.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use arche_core::pack::PackKind;
use arche_core::{CommitHash, Hash32, ObjectHash, Repository, SymbolHash};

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

fn packed_identity(relative: &str) -> Option<(PackKind, Hash32)> {
    let name = relative.rsplit('/').next()?;
    if relative.starts_with("objects/") {
        ObjectHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Object, hash.0))
    } else if relative.starts_with("symbols/") {
        SymbolHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Symbol, hash.0))
    } else if relative.starts_with("commits/") {
        CommitHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Commit, hash.0))
    } else {
        None
    }
}

/// Whether this repository already serves the record a listing named: the loose file under its
/// name, or the same record in a local pack.
///
/// A transfer's listing names records, and a record's name is the whole of what it says: objects,
/// symbols and commits are named after their content, so a repository that serves that record
/// means the transfer has nothing to do for it. The decision is per record, and that is what makes
/// a transfer cost what the two ends differ by rather than what the repository holds.
///
/// "Serves" is not "has a file there" ([`arche_core::store::check_record_content`]): a loose file
/// is written under its final name, so a writer killed halfway, a copy interrupted and a file an
/// older version wrote all leave bytes under a record's name that are not that record - and a
/// transfer that took the name for the record would never carry the one that can be served, so the
/// record would stay unreadable and unrefused by everything a network transport does (a collection
/// pass keeps it, because a live record names it, and a push of the history that names it is refused
/// by the server). The local transport repairs that state by taking the record anyway
/// ([`copy_record_trees`] takes each one the way a transport takes an arrival); this is what lets a
/// fetch over the network repair it too, by carrying the record it was told about.
///
/// A record of a pack is a record the pack earns - the format of a record set is checked whole when
/// the pack is published - so a pack that holds the name answers without reading the record back:
/// the record is there or the name is not held there.
///
/// A pack named by a listing is the one name this cannot be decided from: a pack is
/// named after the record set it holds, and this repository's pack holds its own
/// records - the union of what it fetched and what it committed - which in general
/// is not the set the other end stores. Equal names are equal sets; a different
/// name says nothing, so the pack is carried. Only a server that lists the files on
/// disk names packs at all - one that lists records, as this one does, names every
/// record of the pack instead.
pub(crate) fn local_record_exists(repo: &Repository, relative: &str) -> Result<bool> {
    let path = repo.dir().join(relative);
    if let Some(stem) = relative
        .strip_prefix("packs/")
        .and_then(|rest| rest.strip_suffix(".pack"))
    {
        let Ok(expected) = Hash32::from_hex(stem) else {
            return Ok(false);
        };
        // A pack written by a version that appended to it without renaming still
        // disagrees with its name, so the file is checked against it rather than
        // trusted for existing - the same judgement the writer makes
        // ([`arche_core::pack::occupant`]), so that "already here" means one thing.
        return Ok(arche_core::pack::occupant(&path, expected) == arche_core::pack::Occupant::Earns);
    }
    let Some((kind, hash)) = packed_identity(relative) else {
        return Ok(false);
    };
    match fs::read(&path) {
        Ok(bytes) => Ok(arche_core::store::check_record_content(kind, hash, &bytes).is_ok()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            repo.has_packed_record(kind, hash)
        }
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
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
