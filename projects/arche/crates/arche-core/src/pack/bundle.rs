//! The push transport frame: the bytes one push carries over a session.
//!
//! A bundle is a pack of records beside the ref commands that land them, and its
//! rules are the ones a client-facing frame needs: the count of refs is bounded
//! by what a push may commit, a branch name is checked before it becomes a path,
//! and a count the remaining bytes cannot hold is refused before it becomes a
//! capacity.

use super::*;

/// Magic of the push frame: the bytes every bundle starts with.
const PUSH_BUNDLE_MAGIC: &[u8; 4] = b"PSH2";
/// The one version of the frame this build writes and reads.
const PUSH_BUNDLE_VERSION: u8 = 1;
/// The fixed part of one ref command in the frame: the branch name's length prefix (4), the
/// hash the update was based on (32), the hash it lands on (32) and the force flag (1).
///
/// It is what a ref count has to fit into before the count becomes a capacity
/// ([`decode_bundle`]), and what [`encode_bundle`] writes per command.
const REF_COMMAND_SIZE: usize = 4 + 32 + 32 + 1;

/// One branch update a push asks the receiving repository to make.
#[derive(Debug, Clone)]
pub struct RefCommand {
    /// The branch the update lands on, without the `refs/heads/` prefix. It is validated as a
    /// branch name when the frame is decoded ([`crate::protocol::validate_branch_name`]),
    /// because the receiving side joins it to `refs/heads/` as a path.
    pub branch: String,
    /// The commit the sender believes the branch is at; the receiving side refuses the update
    /// unless the branch is still there (a compare-and-set).
    pub expected: CommitHash,
    /// The commit the branch is moved to.
    pub new: CommitHash,
    /// Whether the update may replace a branch that moved since `expected` (a non-fast-forward
    /// update the caller asked for) instead of being refused.
    pub force: bool,
}

/// The bytes one push carries: a pack of records beside the ref updates that land them.
#[derive(Debug, Clone)]
pub struct PushBundle {
    /// The records the receiving repository gains, as [`encode`]/[`decode`] frame them.
    pub records: Vec<PackRecord>,
    /// The branch updates that make those records reachable, in the order they are applied.
    pub refs: Vec<RefCommand>,
}

/// Frame `bundle` as the bytes a push sends.
///
/// Layout, all integers little-endian:
///
/// ```text
/// magic          4 bytes  b"PSH2"
/// version        1 byte   PUSH_BUNDLE_VERSION (1)
/// pack length    4 bytes  u32, the length of the pack that follows
/// pack           n bytes  encode(&bundle.records)
/// ref count      4 bytes  u32, how many ref commands follow
/// per ref:
///   branch length  4 bytes  u32
///   branch         n bytes  UTF-8, without the `refs/heads/` prefix
///   expected       32 bytes commit hash the update is based on
///   new            32 bytes commit hash the update lands on
///   force          1 byte   0 or 1
/// ```
///
/// A length that does not fit its 32-bit prefix panics here (see [`frame_len`]): the frame is
/// built in memory, so a push that large is already beyond what a transport carries, and
/// writing a wrapped length would produce a frame the receiver decodes at the wrong offsets.
pub fn encode_bundle(bundle: &PushBundle) -> Vec<u8> {
    let pack = encode(&bundle.records);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PUSH_BUNDLE_MAGIC);
    bytes.push(PUSH_BUNDLE_VERSION);
    bytes.extend_from_slice(&frame_len(pack.len(), "a pack of this size").to_le_bytes());
    bytes.extend_from_slice(&pack);
    bytes.extend_from_slice(&frame_len(bundle.refs.len(), "this many refs").to_le_bytes());
    for command in &bundle.refs {
        bytes.extend_from_slice(
            &frame_len(command.branch.len(), "a branch name of this length").to_le_bytes(),
        );
        bytes.extend_from_slice(command.branch.as_bytes());
        bytes.extend_from_slice(command.expected.0.as_bytes());
        bytes.extend_from_slice(command.new.0.as_bytes());
        bytes.push(u8::from(command.force));
    }
    bytes
}

/// `len` as the `u32` one of the frame's length prefixes writes.
///
/// A length that did not fit would be written as a number that names fewer bytes than follow
/// it, and no reader could decode the frame: the end that chose the size is where it fails,
/// with the same message the decode side would otherwise report as a truncated bundle. The
/// frame is built in memory before it is sent, so a length this large is already a push no
/// transport carries; failing here says so instead of shipping a frame the other end cannot
/// read.
fn frame_len(len: usize, what: &str) -> u32 {
    u32::try_from(len).unwrap_or_else(|_| panic!("a push bundle cannot carry {what}"))
}

/// Read the frame [`encode_bundle`] writes.
///
/// The bytes arrive from a client, so every count and name is checked before it is used:
///
/// * a frame shorter than its header, or not starting with the magic, or carrying another
///   version, is refused;
/// * a pack length that runs past the frame, a truncated pack, a pack that does not decode,
///   or trailing bytes after the last ref are refused ([`decode`] has the pack's own rules);
/// * a ref count above [`crate::protocol::MAX_REF_UPDATES`] is refused, and so is a count the
///   remaining bytes cannot hold, before either becomes a capacity;
/// * a branch name that is not valid UTF-8, or that would leave `refs/heads/` as a path
///   (checked by [`crate::protocol::validate_branch_name`]), is refused.
pub fn decode_bundle(bytes: &[u8]) -> Result<PushBundle> {
    if bytes.len() < 9 || &bytes[..4] != PUSH_BUNDLE_MAGIC {
        bail!("invalid push bundle");
    }
    if bytes[4] != PUSH_BUNDLE_VERSION {
        bail!("unsupported push bundle version {}", bytes[4]);
    }
    let pack_len = u32::from_le_bytes(bytes[5..9].try_into().expect("four bytes")) as usize;
    let pack_end = 9usize
        .checked_add(pack_len)
        .context("push bundle size overflow")?;
    let records = decode(bytes.get(9..pack_end).context("push bundle is truncated")?)?;
    let mut position = pack_end;
    let refs_len = read_u32(bytes, &mut position)? as usize;
    // How many refs one push may move is one number for every framing
    // ([`crate::protocol::MAX_REF_UPDATES`]), and it is asked before the count becomes a
    // capacity: a bundle from a client cannot make this end allocate for refs it is going to
    // refuse - nor, in the other direction, carry more of them than a push may commit.
    if refs_len > crate::protocol::MAX_REF_UPDATES {
        bail!(
            "push bundle carries {refs_len} ref updates, more than the {} a push may",
            crate::protocol::MAX_REF_UPDATES
        );
    }
    // A ref command carries a length prefix, two hashes and the force flag, so a
    // count the remaining bytes cannot hold is rejected before it becomes a
    // capacity; the bundle arrives from a client.
    if refs_len > bytes.len().saturating_sub(position) / REF_COMMAND_SIZE {
        bail!(
            "push bundle ref count {refs_len} exceeds the {} bytes that are left",
            bytes.len().saturating_sub(position)
        );
    }
    let mut refs = Vec::with_capacity(refs_len);
    for _ in 0..refs_len {
        let len = read_u32(bytes, &mut position)? as usize;
        let branch = String::from_utf8(
            bytes
                .get(position..position + len)
                .context("push bundle is truncated")?
                .to_vec(),
        )?;
        position += len;
        // A bundle names the branches the receiving side moves to
        // `refs/heads/{branch}`, and it comes from a client: a name holding `..`
        // would be joined as a path out of the refs tree, so it is refused here,
        // where the bundle stops being bytes.
        crate::protocol::validate_branch_name(&branch)
            .with_context(|| format!("push bundle names an invalid branch {branch}"))?;
        let expected = read_hash(bytes, &mut position)?;
        let new = read_hash(bytes, &mut position)?;
        let force = *bytes.get(position).context("push bundle is truncated")? != 0;
        position += 1;
        refs.push(RefCommand {
            branch,
            expected: CommitHash(expected),
            new: CommitHash(new),
            force,
        });
    }
    if position != bytes.len() {
        bail!("push bundle has trailing bytes");
    }
    Ok(PushBundle { records, refs })
}

fn read_u32(bytes: &[u8], position: &mut usize) -> Result<u32> {
    let value = bytes
        .get(*position..*position + 4)
        .context("push bundle is truncated")?;
    *position += 4;
    Ok(u32::from_le_bytes(value.try_into().expect("four bytes")))
}

fn read_hash(bytes: &[u8], position: &mut usize) -> Result<Hash32> {
    let value = bytes
        .get(*position..*position + 32)
        .context("push bundle is truncated")?;
    *position += 32;
    Ok(Hash32::from_bytes(value.try_into().expect("32 bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle_naming(branch: &str) -> Vec<u8> {
        encode_bundle(&PushBundle {
            records: Vec::new(),
            refs: vec![RefCommand {
                branch: branch.to_owned(),
                expected: CommitHash::ZERO,
                new: CommitHash(Hash32::sha256(b"tip")),
                force: false,
            }],
        })
    }

    /// A frame's length prefix is 32 bits, and a length that does not fit has to fail at the
    /// end that chose it: written as `as u32` it would wrap to a smaller number, and the
    /// receiver would read the frame from the wrong offsets and report a corrupt bundle.
    #[test]
    #[should_panic(expected = "a push bundle cannot carry a pack of this size")]
    fn a_length_that_does_not_fit_its_prefix_is_refused() {
        let _ = frame_len(u32::MAX as usize + 1, "a pack of this size");
    }

    #[test]
    fn a_bundle_round_trips_its_ref_commands() {
        let decoded = decode_bundle(&bundle_naming("feature/x")).unwrap();
        assert_eq!(decoded.refs.len(), 1);
        assert_eq!(decoded.refs[0].branch, "feature/x");
    }

    /// A bundle's branch names become `refs/heads/{branch}` in the receiving
    /// repository and the bundle comes from a client, so a name that would leave
    /// the refs tree is refused where the bytes are decoded.
    #[test]
    fn a_bundle_naming_a_branch_outside_the_refs_tree_is_refused() {
        let error = decode_bundle(&bundle_naming("../../../HEAD"))
            .expect_err("traversal through the refs tree");
        assert!(format!("{error:#}").contains("invalid branch name"));
    }
}
