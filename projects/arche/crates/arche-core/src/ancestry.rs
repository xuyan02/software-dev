//! One walk down a commit history.
//!
//! A commit names its parent, and the parent is a record the other end of a
//! transfer uploaded, so a chain can be long, and it can lead back into itself.
//! Every caller that follows a chain therefore has to answer the same two
//! questions - "is this hash one I have already read?" and "has this walk gone on
//! for longer than a request may take?" - and each of them used to answer them
//! with its own set, its own counter and its own error text. The rules were
//! copied per call site, which meant a fix to one of them (a missing bound, the
//! sense of "too deep") did not reach the others, and the call sites already
//! disagreed: [`crate::object::repo::Repository::branch_record_listing`] walked a
//! chain with no bound at all, while a ref update refused one that was too deep.
//!
//! [`Ancestry`] is that walk. It owns the set of commits it has read and the
//! count of how far down one chain it went, so the two judgements have exactly
//! one implementation; a caller supplies where the walk starts, what it does when
//! the chain loops (refuse, or stop because a shared history is being walked
//! once), and where it ends. What the caller does with each commit - collect it,
//! read it back, stop at it - stays with the caller.

use std::collections::HashSet;
use std::fmt;

use anyhow::Result;

use crate::commit::Commit;
use crate::hash::CommitHash;
use crate::object::repo::{MAX_ANCESTRY_DEPTH, Repository};

/// What a walk does with a commit hash it has already read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    /// A hash seen twice is a chain that loops back into itself, and a walk that
    /// answers a question about the whole chain - a ref update, the log of a
    /// branch, the listing of a branch - refuses it instead of reading it again.
    Refuse,
    /// The hash is not walked again, and the walk ends: this is how a set of refs
    /// that share a history is walked once, and it is a normal end, not an error.
    Stop,
}

/// Why a walk ended before the chain did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainError {
    /// The chain leads back into a commit it already visited.
    Loop(CommitHash),
    /// The chain is longer than [`MAX_ANCESTRY_DEPTH`].
    Depth,
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loop(hash) => {
                write!(f, "commit history loops back to {}", hash.to_hex())
            }
            Self::Depth => write!(
                f,
                "commit history is deeper than {MAX_ANCESTRY_DEPTH} commits"
            ),
        }
    }
}

impl std::error::Error for ChainError {}

/// A walk from one commit down its chain of parents.
///
/// The set of read commits is borrowed, so a caller can walk several roots with
/// one set - [`crate::object::repo::Repository::gc`] does, so branches that share
/// a history cost one walk over the part they share - and can read it afterwards
/// ([`Self::seen`]).
pub struct Ancestry<'a> {
    repo: &'a Repository,
    seen: &'a mut HashSet<CommitHash>,
    next: Option<CommitHash>,
    /// The commits the walk ends before reading, when the caller already knows them
    /// as this repository's own past: the value a ref update was based on, or the
    /// The commits the caller named one by one ([`Self::until`],
    /// [`Self::until_all`]).
    stops: HashSet<CommitHash>,
    /// The sets the caller already holds - typically every commit this repository
    /// serves, one entry per commit of the history.
    ///
    /// The walk only ever asks a set `contains`, so a set the caller already holds
    /// is borrowed ([`Self::until_any`]) rather than copied into the walk once per
    /// ref update. The three builders are additive: what a walk was told to stop at
    /// is the union of all of them, whichever order they were called in (a builder
    /// that replaced an earlier one would silently drop stop points, and a walk that
    /// runs past a stop point reads history this repository already checked).
    borrowed_stops: Vec<&'a HashSet<CommitHash>>,
    /// How many commits the walk may read, when the caller asked for the first
    /// few rather than for the whole chain.
    limit: Option<usize>,
    depth: usize,
    repeat: Repeat,
}

impl<'a> Ancestry<'a> {
    /// Start at `start`, reading commits down its parents.
    pub fn new(
        repo: &'a Repository,
        start: CommitHash,
        seen: &'a mut HashSet<CommitHash>,
        repeat: Repeat,
    ) -> Self {
        Self {
            repo,
            seen,
            next: (!start.is_zero()).then_some(start),
            stops: HashSet::new(),
            borrowed_stops: Vec::new(),
            limit: None,
            depth: 0,
            repeat,
        }
    }

    /// End the walk before it reads `stop`.
    ///
    /// This is the "everything this update brought" form: a ref update walks down
    /// to the value it was based on, and that commit is this repository's own past
    /// - checked when the ref first reached it - so it is not read again.
    pub fn until(mut self, stop: Option<CommitHash>) -> Self {
        if let Some(stop) = stop {
            self.stops.insert(stop);
        }
        self
    }

    /// End the walk before it reads any of `stops`, each of which the caller already
    /// knows as this repository's own past.
    ///
    /// One value is not always enough to say where what a request brought ends: a
    /// new branch has no value it was based on, but the history it points at is the
    /// history this repository already serves whenever a branch serves a commit in it -
    /// a branch created on a commit another branch serves, at its tip or under it, is
    /// the normal case, and those commits were checked when a branch first reached them.
    ///
    /// The set is the caller's, and the walk only ever asks it whether it holds a commit,
    /// so it is borrowed as it is: a ref update's set is every commit the repository
    /// serves, and copying it into the walk would cost a set the size of the history per
    /// ref update. A caller that has values rather than a set gives them to
    /// [`Self::until_all`].
    pub fn until_any(mut self, stops: &'a HashSet<CommitHash>) -> Self {
        if !stops.is_empty() {
            self.borrowed_stops.push(stops);
        }
        self
    }

    /// End the walk before it reads any of `stops`, which the walk takes as its own.
    ///
    /// This is [`Self::until_any`] for a caller that holds the commits, not a set of them:
    /// a few values are copied into the set the walk keeps, and a caller that already holds
    /// the whole set borrows it instead.
    pub fn until_all(mut self, stops: impl IntoIterator<Item = CommitHash>) -> Self {
        self.stops.extend(stops);
        self
    }

    /// End the walk once it has read `limit` commits.
    ///
    /// This is the "the first few of a history" form: a caller that answers with
    /// the tip - or with the first N commits - never needs the rest of the chain,
    /// so the bound belongs to the walk. A chain that is longer than `limit` is
    /// then a normal end, not [`ChainError::Depth`] and not
    /// [`ChainError::Loop`]: what lies below the last commit the caller asked for
    /// is not read, so it cannot be judged either.
    pub fn at_most(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// The commits this walk has read so far.
    pub fn seen(&self) -> &HashSet<CommitHash> {
        self.seen
    }

    /// How far down the chain the walk has gone.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// The next commit of the chain, or `None` when the chain ends (or the walk
    /// was told to stop).
    ///
    /// A chain longer than [`MAX_ANCESTRY_DEPTH`] and a chain that loops are
    /// [`ChainError`]s; what a caller does with them - refuse the request, or
    /// report which ref is unusable - is the caller's answer.
    pub fn next_commit(&mut self) -> Result<Option<(CommitHash, Commit)>> {
        let Some(hash) = self.step()? else {
            return Ok(None);
        };
        let commit = self.repo.read_commit(hash)?;
        self.next = commit.parent;
        Ok(Some((hash, commit)))
    }

    /// The next commit of the chain, read by `read` instead of
    /// [`Repository::read_commit`].
    ///
    /// A caller that has to read a commit in a particular way - a ref update reads
    /// every commit of what it brought back through
    /// `Repository::verify_record` first, and names the ref in the error when one of
    /// them cannot be served - hands its own reader here. The set of read commits,
    /// the loop check and the depth bound stay in one place either way; only the
    /// read itself belongs to the caller.
    pub fn next_read(
        &mut self,
        read: impl FnOnce(CommitHash) -> Result<Commit>,
    ) -> Result<Option<(CommitHash, Commit)>> {
        let Some(hash) = self.step()? else {
            return Ok(None);
        };
        let commit = read(hash)?;
        self.next = commit.parent;
        Ok(Some((hash, commit)))
    }

    /// Everything a walk does before reading a commit: end at the stop, end at a
    /// zero parent, count the depth, and check the hash against the set.
    fn step(&mut self) -> Result<Option<CommitHash>> {
        let Some(hash) = self.next.take() else {
            return Ok(None);
        };
        if hash.is_zero()
            || self.stops.contains(&hash)
            || self
                .borrowed_stops
                .iter()
                .any(|stops| stops.contains(&hash))
        {
            return Ok(None);
        }
        if self.limit.is_some_and(|limit| self.depth >= limit) {
            // The caller asked for fewer commits than the chain holds, so the walk
            // ends here: nothing below the last one it asked for is read.
            return Ok(None);
        }
        self.depth += 1;
        if self.depth > MAX_ANCESTRY_DEPTH {
            return Err(ChainError::Depth.into());
        }
        if !self.seen.insert(hash) {
            return match self.repeat {
                Repeat::Refuse => Err(ChainError::Loop(hash).into()),
                Repeat::Stop => Ok(None),
            };
        }
        Ok(Some(hash))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::hash::{Hash32, ObjectHash};
    use crate::object::repo::Repository;
    use crate::util::fanout_path;

    /// Write a commit record that names `parent`, and answer its hash.
    fn commit(repo: &Repository, parent: Option<CommitHash>) -> CommitHash {
        let commit = Commit {
            parent,
            root: ObjectHash(Hash32::ZERO),
            message: "chain".to_owned(),
            author: "test".to_owned(),
            timestamp: 0,
            objects: Vec::new(),
        };
        let hash = commit.hash();
        let path = fanout_path(&repo.dir().join("commits"), hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, commit.encode()).unwrap();
        hash
    }

    /// A chain that leads back into itself is refused by a walk that answers for a
    /// whole chain, and stops when the walk is a set of roots that share a history:
    /// the judgement is the walk's, not the caller's.
    #[test]
    fn a_loop_is_refused_or_stopped_by_the_walk() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        let second = commit(&repo, Some(head));
        // A record's name need not match its content (that is what the bound on a
        // walk is for), so `head`'s record is rewritten to point back at the commit
        // that names it: the chain `second -> head -> second` loops.
        let bootstrap = repo.read_commit(head).unwrap();
        let looped = Commit {
            parent: Some(second),
            ..bootstrap
        };
        let path = fanout_path(&repo.dir().join("commits"), head.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, looped.encode()).unwrap();

        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(&repo, second, &mut seen, Repeat::Refuse);
        assert!(walk.next_commit().unwrap().is_some());
        assert!(walk.next_commit().unwrap().is_some());
        let error = walk.next_commit().unwrap_err();
        assert!(matches!(
            error.downcast_ref::<ChainError>(),
            Some(ChainError::Loop(_))
        ));

        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(&repo, second, &mut seen, Repeat::Stop);
        let mut read = 0;
        while walk.next_commit().unwrap().is_some() {
            read += 1;
        }
        assert_eq!(read, 2, "a stopping walk read a commit twice");
    }

    /// The walk ends before the commit it was told to stop at, and that commit is
    /// not read: a ref update walks what it brought, not the repository's own past.
    #[test]
    fn a_walk_stops_before_the_commit_it_was_told_to() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let top = commit(&repo, Some(base));

        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(&repo, top, &mut seen, Repeat::Refuse).until(Some(base));
        let first = walk.next_commit().unwrap().unwrap();
        assert_eq!(first.0, top);
        assert!(walk.next_commit().unwrap().is_none());
        assert!(!seen.contains(&base), "the stop commit was read");
    }

    /// A walk ends before any of the commits it was told to stop at - the ones a
    /// repository already serves - and reads none of them.
    #[test]
    fn a_walk_stops_before_any_commit_it_was_told_to() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let second = commit(&repo, Some(base));
        let third = commit(&repo, Some(second));

        let mut seen = HashSet::new();
        let mut walk =
            Ancestry::new(&repo, third, &mut seen, Repeat::Refuse).until_all([base, second]);
        let first = walk.next_commit().unwrap().unwrap();
        assert_eq!(first.0, third);
        assert!(walk.next_commit().unwrap().is_none());
        assert!(
            !seen.contains(&second),
            "the walk read a commit it was told to stop at"
        );
        assert!(!seen.contains(&base));
    }

    /// The three ways of naming a stop point are additive: a walk told to stop at a
    /// value and then at a set of commits ends at whichever it reaches first,
    /// whichever order the builders were called in. Replacing the earlier stops
    /// would walk past history this repository already checked (and, for a
    /// `Repeat::Refuse` caller sharing `seen`, refuse a legitimate update).
    #[test]
    fn a_walk_stops_at_every_commit_it_was_told_to_whichever_order() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let second = commit(&repo, Some(base));
        let third = commit(&repo, Some(second));

        // `until` first, `until_any` second: the earlier stop point survives.
        let mut seen = HashSet::new();
        let mut served = HashSet::new();
        served.insert(third);
        {
            let mut walk = Ancestry::new(&repo, third, &mut seen, Repeat::Refuse)
                .until(Some(second))
                .until_any(&served);
            assert!(
                walk.next_commit().unwrap().is_none(),
                "a served commit was read"
            );
        }

        // `until_any` first, `until_all` second: the borrowed set survives.
        let mut seen = HashSet::new();
        let mut served = HashSet::new();
        served.insert(second);
        let mut walk = Ancestry::new(&repo, third, &mut seen, Repeat::Refuse)
            .until_any(&served)
            .until_all([base]);
        let first = walk.next_commit().unwrap().unwrap();
        assert_eq!(first.0, third);
        assert!(
            walk.next_commit().unwrap().is_none(),
            "a served commit was read"
        );
        assert!(
            !seen.contains(&second),
            "the borrowed stop point was dropped"
        );
    }

    /// A walk told to read at most a few commits ends there, and ends normally:
    /// what lies below the last commit it was asked for is not read, so it is not
    /// judged either - not for looping, and not for being deeper than one request
    /// may walk.
    #[test]
    fn a_walk_of_a_few_commits_does_not_read_the_rest() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let second = commit(&repo, Some(base));
        let third = commit(&repo, Some(second));

        let mut seen = HashSet::new();
        {
            let mut walk = Ancestry::new(&repo, third, &mut seen, Repeat::Refuse).at_most(2);
            let first = walk.next_commit().unwrap().unwrap();
            assert_eq!(first.0, third);
            let next = walk.next_commit().unwrap().unwrap();
            assert_eq!(next.0, second);
            assert!(walk.next_commit().unwrap().is_none());
            assert!(!walk.seen().contains(&base), "the walk read past its limit");
            assert_eq!(walk.depth(), 2, "the limit was counted as depth");
        }
        assert!(!seen.contains(&base));

        // Nothing is read at all when nothing is asked for.
        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(&repo, third, &mut seen, Repeat::Refuse).at_most(0);
        assert!(walk.next_commit().unwrap().is_none());
        assert!(seen.is_empty());
    }
}
