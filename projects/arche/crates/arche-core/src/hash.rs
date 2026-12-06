use std::fmt;

use sha2::{Digest, Sha256};

/// A 32-byte SHA-256 digest used throughout Arche.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash32([u8; 32]);

impl Default for Hash32 {
    fn default() -> Self {
        Self::ZERO
    }
}

impl Hash32 {
    /// The all-zero digest. It is the "no value" sentinel the domain newtypes inherit, not a
    /// digest any content hashes to.
    pub const ZERO: Self = Self([0; 32]);

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn sha256(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self(hasher.finalize().into())
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn is_zero(&self) -> bool {
        self.0 == [0; 32]
    }

    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    /// Parse the text a name is written as: exactly 64 hexadecimal characters, in either
    /// case.
    ///
    /// The character set is checked before any chunk is parsed, so a chunk such as `"+1"`,
    /// which `u8::from_str_radix` would accept, is refused along with every other text this
    /// spelling does not allow: `from_hex(s).to_hex() == s` holds for the text [`Hash32::to_hex`]
    /// writes, and only for it. Upper case is read as the same digest and written back in
    /// lower case, so a caller that has the text of a name and wants it back asks `to_hex()`.
    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            anyhow::bail!("hash must be 64 hex characters");
        }
        let mut bytes = [0u8; 32];
        for (index, chunk) in text.as_bytes().chunks_exact(2).enumerate() {
            let chunk = std::str::from_utf8(chunk)?;
            bytes[index] =
                u8::from_str_radix(chunk, 16).map_err(|_| anyhow::anyhow!("invalid hex hash"))?;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Debug for Hash32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Display for Hash32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The name of a symbol's text, and the key of every qname-keyed table.
///
/// It is the SHA-256 of the text itself ([`SymbolHash::of`]), so the same text always names
/// the same symbol, and a table keyed by it is a table keyed by qname.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SymbolHash(pub Hash32);

impl Default for SymbolHash {
    fn default() -> Self {
        Self::ZERO
    }
}

impl SymbolHash {
    /// The zero hash: the "no value" sentinel, returned by `Default` as well. A symbol
    /// whose text hashes to it cannot exist, so zero names nothing rather than some text.
    pub const ZERO: Self = Self(Hash32::ZERO);

    pub fn of(text: &str) -> Self {
        Self(Hash32::sha256(text.as_bytes()))
    }

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }

    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        Ok(Self(Hash32::from_hex(text)?))
    }
}

/// The name of an object record: the hash of the bytes [`crate::object::Object::write`] wrote
/// for it.
///
/// It is what `objects/` is keyed by and what a snapshot or a commit stores as the value of
/// a qname. It is not a [`SymbolHash`]: both are 32 bytes, but one names a record and the
/// other names text, so they never convert into each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectHash(pub Hash32);

impl From<ObjectHash> for Hash32 {
    fn from(value: ObjectHash) -> Self {
        value.0
    }
}

impl Default for ObjectHash {
    fn default() -> Self {
        Self::ZERO
    }
}

impl ObjectHash {
    /// The zero hash: the "no value" sentinel, returned by `Default` as well. The legacy
    /// record readers use it for a field that is empty, and a record's hash is never zero.
    pub const ZERO: Self = Self(Hash32::ZERO);

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }

    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        Ok(Self(Hash32::from_hex(text)?))
    }
}

/// A git commit id: the hash of a commit in the source repository the objects were read
/// from ([`crate::object::Root::source_commit`]), not the name of an Arche commit record.
///
/// This and [`CommitHash`] are different things with the same shape: this one comes from
/// git and is carried in the source records, while a `CommitHash` names an Arche commit
/// record in this repository.
///
/// `Display` is implemented for this newtype and for [`Hash32`] only: a git commit id is
/// printed as itself, while the qname, object and commit names are formatted explicitly
/// through `to_hex()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GitCommit(pub Hash32);

impl Default for GitCommit {
    fn default() -> Self {
        Self::ZERO
    }
}

impl GitCommit {
    /// The zero hash: the "no value" sentinel, returned by `Default` as well. It stands for
    /// a source that has no git commit (a repository that was never synced).
    pub const ZERO: Self = Self(Hash32::ZERO);

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }

    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        Ok(Self(Hash32::from_hex(text)?))
    }
}

impl fmt::Display for GitCommit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The name of an Arche commit record: the hash of [`crate::commit::Commit::encode`].
///
/// It is what `commits/` is keyed by and what a ref points at. It is not a [`GitCommit`]:
/// that one is a git commit id in the source repository, this one names a commit of this
/// repository's own history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitHash(pub Hash32);

impl CommitHash {
    /// The zero hash: the "no value" sentinel. A commit with no parent is written as zero
    /// ([`crate::commit::Commit`]), which is the one way this value arises: unlike the other
    /// newtypes here, `CommitHash` does not implement `Default` - "no commit" is carried by
    /// [`crate::commit::Commit::parent`] being `None`, not by a default value.
    pub const ZERO: Self = Self(Hash32::ZERO);

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }

    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        Ok(Self(Hash32::from_hex(text)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_hex_round_trip() {
        let hash = Hash32::sha256(b"arche");
        assert_eq!(Hash32::from_hex(&hash.to_hex()).unwrap(), hash);
    }

    #[test]
    fn a_hash_text_is_only_the_hexadecimal_spelling_to_hex_writes() {
        // `u8::from_str_radix` accepts a leading `+`, so a byte-wise parse on its own would
        // accept `+1` for `01` and hand back a digest that `to_hex()` writes differently.
        let signed = format!("+1{}", "0".repeat(62));
        assert!(Hash32::from_hex(&signed).is_err());
        assert!(Hash32::from_hex(&"g".repeat(64)).is_err());
        assert!(Hash32::from_hex(&"é".repeat(32)).is_err());
        assert!(Hash32::from_hex(&"0".repeat(63)).is_err());

        // Upper case is the one spelling `to_hex()` never writes that is still read: it is
        // the same digest, and it comes back lower case. That is why the property the
        // parser keeps is `from_hex(to_hex(h)) == h`, not `from_hex(s).to_hex() == s` for
        // every accepted `s`.
        let upper = "A".repeat(64);
        assert_eq!(Hash32::from_hex(&upper).unwrap().to_hex(), "a".repeat(64));
    }

    #[test]
    fn zero_hash_is_none() {
        assert!(Hash32::ZERO.is_zero());
        assert!(!Hash32::sha256(b"").is_zero());
    }
}
