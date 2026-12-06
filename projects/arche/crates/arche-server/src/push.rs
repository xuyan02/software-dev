//! One push, committed once: the branch rule, the refs it moves, what it publishes.

use std::borrow::Cow;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};

use arche_core::pack::{PackKind, PackRecord, PushBundle};
use arche_core::protocol::validate_branch_name;
use arche_core::{CommitHash, Repository};

use crate::session::PushSession;

/// Most bytes one ref line of a push may occupy.
///
/// A line of a push comes from a client and the block of one push is held in memory until
/// the refs are checked, so the line - and how many of them a push may carry - is bounded
/// here, where both transports read them, and not by the transport that framed them.
pub(crate) const MAX_REF_LINE: usize = 4096;

// Most ref updates one push may carry, however it framed them
// (`arche_core::protocol::MAX_REF_UPDATES`): the bundle path and the ref lines are held to the
// one number where the push is committed (`Push::commit`), which is the reason it is checked
// there as well - a framing that let more through is refused before any of the push is
// published. A `//` and not a `///` because `push` is a private module and this is a
// `pub(crate) use`: neither is rendered, so a doc comment here would document nothing.
pub(crate) use arche_core::protocol::MAX_REF_UPDATES;

/// One ref update of a push, as `REFSET` and `PUT refs` carry it.
///
/// The fields are named because a line carries them by position only
/// (`branch<TAB>expected<TAB>new[<TAB>force]`, [`ref_update`]) and a bundle's command carries the
/// same four ([`push_updates`]): a caller that builds or reads one names the field it means
/// instead of an index, and putting two of them in the wrong order is a compile error rather
/// than a push to the wrong commit.
#[derive(Debug)]
pub(crate) struct RefUpdate {
    /// The ref this update moves, as the path under `.arche`: `refs/heads/{branch}`.
    pub(crate) branch: String,
    /// The value the client last saw the ref at, or `None` for "compare no old value" - the
    /// all-zero hash of a line, and the all-zero `expected` of a bundle command, which say the
    /// same thing.
    pub(crate) expected: Option<CommitHash>,
    /// The commit the ref is moved to.
    pub(crate) new: CommitHash,
    /// Whether the update overwrites a branch that moved since `expected`.
    pub(crate) force: bool,
}

impl RefUpdate {
    /// This update as the tuple the repository's write path takes.
    ///
    /// `Repository::update_refs_transaction` is written in terms of the four values by position,
    /// and it is the one place they cross an API that spells no field: naming them here, once,
    /// is what keeps the order from being read off a call site.
    fn as_update(&self) -> (String, Option<CommitHash>, CommitHash, bool) {
        (self.branch.clone(), self.expected, self.new, self.force)
    }
}

/// Parse one ref line of a push: `branch<TAB>expected<TAB>new[<TAB>force]`.
///
/// The branch becomes `refs/heads/{branch}` under `.arche`, and both the line and
/// the bundle commands it stands next to come from the client. `Path::join` keeps
/// `..`, so a name holding one is refused here, where the line is parsed, rather
/// than when it has already become a path out of the refs tree.
pub(crate) fn ref_update(fields: &[&str]) -> Result<RefUpdate> {
    let branch = fields[0];
    validate_branch_name(branch).with_context(|| format!("invalid branch name {branch}"))?;
    let expected = CommitHash::from_hex(fields[1])?;
    let new = CommitHash::from_hex(fields[2])?;
    let force = fields.get(3).is_some_and(|value| *value == "1");
    Ok(RefUpdate {
        branch: format!("refs/heads/{branch}"),
        expected: (!expected.is_zero()).then_some(expected),
        new,
        force,
    })
}

/// Put the records a push moved into packs, and say so if that fails.
///
/// What a push leaves behind is loose records, and what this costs is what the push
/// carried: the records are published as a pack of their own and the packs already in
/// the repository are left where they are ([`Repository::pack_arrivals`]).
pub(crate) fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.pack_arrivals() {
        eprintln!("arche-server: repack after {context} failed: {error:#}");
    }
}

/// One push, from the records a client uploaded to the refs it asks to move.
///
/// This is the one implementation of "commit a push", and the four commands that carry
/// one use it: HTTP `PUT refs` (records uploaded one at a time) and `POST /push` (one
/// bundle), stdio `REFSET` and `BUNDLE`. A transport decodes what the client sent into
/// this value and encodes the answer; how a push is committed - what is published, when
/// the refs move, what is repacked - is not a transport's business, because every copy of
/// it was a place where a rule could differ (a transaction on one transport and one ref
/// at a time on another, a `409` on one and a plain error on the other).
pub(crate) struct Push {
    /// The area this push staged its records in; `None` for a push whose records
    /// arrived in separate record writes.
    session: Option<Arc<PushSession>>,
    /// One ref update per ref the client asked to move.
    updates: Vec<RefUpdate>,
    /// What the repack this push leaves behind is logged as having followed.
    what: &'static str,
    /// The branch rule this push is judged by ([`PushPolicy`]).
    policy: PushPolicy,
}

impl Push {
    pub(crate) fn new(
        session: Option<Arc<PushSession>>,
        updates: Vec<RefUpdate>,
        what: &'static str,
        policy: PushPolicy,
    ) -> Self {
        Self {
            session,
            updates,
            what,
            policy,
        }
    }

    /// Judge the branch rule, publish what the session staged, move the refs, and repack.
    ///
    /// The records a push published become reachable only when the refs move, so the two
    /// steps are one critical section: see [`Repository::write_guard`]. A record the
    /// bundle is not allowed to store refuses the push the same way a refused ref update
    /// does - the push as a whole did not happen - and the session is given up either
    /// way: published on success, dropped on failure.
    ///
    /// The branch rule is judged first, and here: a push that may not move a branch must
    /// not make the records it carried reachable either, and which transport decoded the
    /// refs is not part of the rule ([`PushPolicy::check`]).
    pub(crate) fn commit(self, repo: &Repository) -> Result<()> {
        // How many refs one push may move is one answer for every framing, and this is the one
        // place a push is committed: the lines a transport read are bounded as it read them
        // ([`RefUpdates`]) and a bundle's are bounded as it is decoded, but neither transport
        // decides the rule - a push they let through is refused here, before any of it is
        // published.
        if self.updates.len() > MAX_REF_UPDATES {
            bail!("a push carries more than {MAX_REF_UPDATES} ref updates");
        }
        self.policy.check(&self.updates)?;
        let updates = self
            .updates
            .iter()
            .map(RefUpdate::as_update)
            .collect::<Vec<_>>();
        let result = {
            let _records = repo.write_guard()?;
            let published = match &self.session {
                Some(session) => repo.publish_incoming(session.area()).map(|_| ()),
                None => Ok(()),
            };
            published.and_then(|()| repo.update_refs_transaction(&updates))
        };
        drop(self.session);
        result?;
        repack_quiet(repo, self.what);
        Ok(())
    }
}

/// The branch-protection rule one push is judged by.
///
/// A push carries its policy with it, so the rule is evaluated where the push is committed
/// ([`Push::commit`]) and not by whichever transport decoded it: the same ref updates are
/// refused or allowed for the same reason whether they arrived over HTTP or over a stdio
/// session, and there is no second place for the two to drift apart. What the transports
/// supply differently is *who is pushing* - HTTP reads that from the bearer token of the
/// request, a stdio session from the process that started it
/// ([`crate::stdio::StdioIdentity`]) - and
/// that identity is the only thing the rule is given besides the refs.
#[derive(Debug, Clone)]
pub(crate) struct PushPolicy {
    /// The branches only the admin may move; one value shared by every push of a server.
    protected: Arc<[String]>,
    /// Whether the client that sent this push is the admin.
    admin: bool,
}

impl PushPolicy {
    pub(crate) fn new(protected: impl Into<Arc<[String]>>, admin: bool) -> Self {
        Self {
            protected: protected.into(),
            admin,
        }
    }

    /// Refuse a push that moves a branch only the admin may move.
    ///
    /// The ref updates are the client's, so only a branch of `refs/heads/` can be a
    /// protected name; a ref outside that tree is not a branch and is judged by the ref
    /// checks of the transaction alone.
    pub(crate) fn check(&self, updates: &[RefUpdate]) -> Result<()> {
        if self.admin {
            return Ok(());
        }
        for update in updates {
            let Some(branch) = update.branch.strip_prefix("refs/heads/") else {
                continue;
            };
            if self.protected.iter().any(|protected| protected == branch) {
                return Err(ProtectedBranch(branch.to_owned()).into());
            }
        }
        Ok(())
    }
}

/// The push a protected branch refused.
///
/// A type of its own because the answer is decided by it and not by the error's text: a
/// refused branch is `403` - the client may push, just not there - and every other refusal
/// is `409` ([`crate::routes::Answer::Forbidden`], [`crate::routes::Answer::Conflict`]),
/// while stdio writes the same sentence in its one `ERR` frame. Both transports read the
/// same value, so they cannot disagree about which refusal this was.
#[derive(Debug)]
pub(crate) struct ProtectedBranch(String);

impl std::fmt::Display for ProtectedBranch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "protected branch {} may only be moved by the admin",
            self.0
        )
    }
}

impl std::error::Error for ProtectedBranch {}

/// A record of a bundle that is not one a bundle may carry.
///
/// Both parts a record is stored as - the name its hash spells and the payload behind it -
/// come from the client, so a record that is none of them is the request's own answer (`400`)
/// and not this server's failure: a caller that answers requests tells the two apart by this
/// type, as it does with [`SessionFull`](crate::session::SessionFull) and
/// [`SessionGivenUp`](crate::session::SessionGivenUp). The rest of what staging a bundle can
/// fail on is writing the area, which is `500`.
#[derive(Debug)]
pub(crate) struct InvalidBundleRecord(String);

impl std::fmt::Display for InvalidBundleRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for InvalidBundleRecord {}

/// The ref commands of a bundle, as the updates the push carries.
///
/// A bundle's branch name becomes a ref path under `.arche`, exactly like a ref line's,
/// so it is checked here - where a push is built - for every command that carries one.
pub(crate) fn push_updates(bundle: &PushBundle) -> Result<Vec<RefUpdate>> {
    bundle
        .refs
        .iter()
        .map(|command| {
            validate_branch_name(&command.branch)
                .with_context(|| format!("invalid branch name {}", command.branch))?;
            Ok(RefUpdate {
                branch: format!("refs/heads/{}", command.branch),
                expected: (!command.expected.is_zero()).then_some(command.expected),
                new: command.new,
                force: command.force,
            })
        })
        .collect()
}

/// Stage the records of `bundle` in `session`, under the paths a record is stored
/// under.
///
/// One implementation for the two transports that carry a bundle: what a bundle record
/// is stored as is a property of the record format, not of the wire it arrived over.
pub(crate) fn stage_bundle(session: &PushSession, bundle: &PushBundle) -> Result<()> {
    for record in &bundle.records {
        let (relative, bytes) = bundle_record(record)?;
        session.stage(&relative, &bytes)?;
    }
    Ok(())
}

/// Relative record path, and the bytes stored under it, of one bundle record.
///
/// A bundle comes from a client, so both are checked before they become a path
/// under the repository: the hash names the file, and an object payload carries
/// the prefix its loose record is stored with.
///
/// The bytes are borrowed from the record unless the record's own form has to be
/// prefixed (an object payload), so staging a bundle does not copy every record a
/// second time: the bundle it was decoded from already owns them.
pub(crate) fn bundle_record<'a>(record: &'a PackRecord) -> Result<(String, Cow<'a, [u8]>)> {
    if record.hash.is_zero() {
        return Err(InvalidBundleRecord("bundle contains a zero hash".to_owned()).into());
    }
    let hex = record.hash.to_hex();
    let relative = match record.kind {
        PackKind::Object => format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Symbol => format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Commit => format!("commits/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Pack => format!("packs/{hex}.pack"),
    };
    let bytes = if record.kind == PackKind::Object {
        if record.payload.len() < 2 {
            return Err(InvalidBundleRecord("object bundle record is too short".to_owned()).into());
        }
        let mut bytes = b"DSO2".to_vec();
        bytes.extend_from_slice(&record.payload);
        Cow::Owned(bytes)
    } else {
        Cow::Borrowed(record.payload.as_slice())
    };
    Ok((relative, bytes))
}

/// The ref updates one push asks for, as the lines of it make them.
///
/// Both transports read ref lines - HTTP `PUT refs` out of its body, stdio `REFSET` out
/// of its block - and both have to judge every line the same way: skip what is not a ref
/// line at all, refuse what is not a valid one, and bound how long a line and how many
/// updates one push may carry. That judgement is here, once, so the two transports cannot
/// disagree about which pushes they accept.
#[derive(Default)]
pub(crate) struct RefUpdates {
    updates: Vec<RefUpdate>,
    refusal: Option<anyhow::Error>,
}

impl RefUpdates {
    /// Take one line of a push.
    pub(crate) fn line(&mut self, line: &str) {
        if self.refusal.is_some() {
            return;
        }
        // A line is as bounded as a command line is: the block of one push is held in
        // memory until the refs are checked, so one line may not choose the allocation.
        if line.len() > MAX_REF_LINE {
            return self.too_long();
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 3 {
            return;
        }
        match ref_update(&fields) {
            Ok(update) if self.updates.len() < MAX_REF_UPDATES => self.updates.push(update),
            Ok(_) => {
                self.refusal = Some(anyhow!(
                    "a push carries more than {MAX_REF_UPDATES} ref updates"
                ))
            }
            Err(error) => self.refusal = Some(error),
        }
    }

    /// Note a line the transport refused to read at all.
    pub(crate) fn too_long(&mut self) {
        self.refusal
            .get_or_insert_with(|| anyhow!("ref line is longer than {MAX_REF_LINE} bytes"));
    }

    /// The refs of this push, or the reason it is refused.
    pub(crate) fn finish(self) -> Result<Vec<RefUpdate>> {
        match self.refusal {
            Some(error) => Err(error),
            None => Ok(self.updates),
        }
    }
}

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use crate::push::{MAX_REF_UPDATES, Push, PushPolicy, RefUpdate, RefUpdates};
    use arche_core::pack::{PushBundle, RefCommand, decode_bundle, encode_bundle};
    use arche_core::{CommitHash, Repository};
    use tempfile::TempDir;

    /// A push is committed in one place, and both transports reach it: the HTTP and
    /// stdio commands differ in what they decode, not in what they do. The test that
    /// pins the shared step is the value it builds - one ref update per ref the client
    /// asked for, refused when it names more than a push may carry.
    #[test]
    fn a_push_is_as_many_refs_as_the_client_named_and_no_more() {
        let zero = "0".repeat(64);
        let first = "1".repeat(64);
        let second = "2".repeat(64);
        let mut refs = RefUpdates::default();
        refs.line(&format!("main\t{zero}\t{first}\t0"));
        refs.line("not a ref line");
        // A non-zero expectation is the value the client last saw the ref at.
        refs.line(&format!("feature/x\t{first}\t{second}\t1"));
        let updates = refs.finish().unwrap();
        assert_eq!(updates.len(), 2, "{updates:?}");
        assert_eq!(updates[0].branch, "refs/heads/main");
        assert_eq!(
            updates[0].expected, None,
            "a zero expectation is no expectation"
        );
        assert!(updates[1].expected.is_some());
        assert!(updates[1].force, "the force flag was lost");

        let mut too_many = RefUpdates::default();
        let line = format!("main\t{zero}\t{first}\t0");
        for _ in 0..=MAX_REF_UPDATES {
            too_many.line(&line);
        }
        assert!(
            too_many.finish().is_err(),
            "a push carried more ref updates than one push may"
        );
    }
    /// How many refs one push may move is one answer for both ways a push can arrive, and the bundle
    /// is held to it twice: where it stops being bytes - so a count the sender chose never becomes an
    /// allocation here - and where every push is committed, which is the one place all four commands
    /// reach.
    #[test]
    fn a_bundle_is_as_many_refs_as_a_push_may_carry_and_no_more() {
        let mut bundle = PushBundle {
            records: Vec::new(),
            refs: Vec::new(),
        };
        for _ in 0..=MAX_REF_UPDATES {
            bundle.refs.push(RefCommand {
                branch: "main".to_owned(),
                expected: CommitHash::ZERO,
                new: CommitHash::ZERO,
                force: false,
            });
        }
        let error = decode_bundle(&encode_bundle(&bundle))
            .expect_err("a bundle carrying more refs than a push may was decoded");
        assert!(
            format!("{error:#}").contains(&MAX_REF_UPDATES.to_string()),
            "the bundle was refused for another reason: {error:#}"
        );

        // The same count on the path the transports build: a push is committed in one place, and a
        // count neither framing refused is refused there, before any of it is published.
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let token = bundle.refs.remove(0);
        let updates = bundle
            .refs
            .iter()
            .chain(std::iter::once(&token))
            .map(|command| RefUpdate {
                branch: format!("refs/heads/{}", command.branch),
                expected: None,
                new: command.new,
                force: command.force,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), MAX_REF_UPDATES + 1);
        let push = Push::new(
            None,
            updates,
            "test push",
            PushPolicy::new(Vec::new(), true),
        );
        let error = push
            .commit(&repo)
            .expect_err("a push with more refs than one push may was committed");
        assert!(
            format!("{error:#}").contains(&MAX_REF_UPDATES.to_string()),
            "the push was refused for another reason: {error:#}"
        );
    }
}
