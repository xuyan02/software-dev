//! The push transport frame: the bytes one push carries over a session.
//!
//! A bundle is a pack of records beside the ref commands that land them, and its
//! rules are the ones a client-facing frame needs: the count of refs is bounded
//! by what a push may commit, a branch name is checked before it becomes a path,
//! and a count the remaining bytes cannot hold is refused before it becomes a
//! capacity.

use super::*;

#[derive(Debug, Clone)]
pub struct RefCommand {
    pub branch: String,
    pub expected: CommitHash,
    pub new: CommitHash,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct PushBundle {
    pub records: Vec<PackRecord>,
    pub refs: Vec<RefCommand>,
}

pub fn encode_bundle(bundle: &PushBundle) -> Vec<u8> {
    let pack = encode(&bundle.records);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"PSH2");
    bytes.push(1);
    bytes.extend_from_slice(&(pack.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&pack);
    bytes.extend_from_slice(&(bundle.refs.len() as u32).to_le_bytes());
    for command in &bundle.refs {
        bytes.extend_from_slice(&(command.branch.len() as u32).to_le_bytes());
        bytes.extend_from_slice(command.branch.as_bytes());
        bytes.extend_from_slice(command.expected.0.as_bytes());
        bytes.extend_from_slice(command.new.0.as_bytes());
        bytes.push(u8::from(command.force));
    }
    bytes
}

pub fn decode_bundle(bytes: &[u8]) -> Result<PushBundle> {
    if bytes.len() < 9 || &bytes[..4] != b"PSH2" {
        bail!("invalid push bundle");
    }
    if bytes[4] != 1 {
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
    if refs_len > bytes.len().saturating_sub(position) / 69 {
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
mod bundle_tests {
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
