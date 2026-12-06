use anyhow::{Context, Result, bail};

use crate::hash::{Hash32, ObjectHash, SymbolHash};

#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    /// Write `bytes` verbatim: no count, no framing.
    ///
    /// This is the one way to put bytes into a record without a length prefix, so the
    /// record layout a reader decodes is the layout this method wrote.
    pub fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// An alias of [`Writer::raw`], kept because "write these bytes" also reads naturally.
    ///
    /// The two names do the same thing and either may be used; new code should prefer
    /// [`Writer::raw`], which is also what every record layout in this crate calls. The
    /// matching [`Reader::bytes`] is not an alias of anything: it reads `len` bytes and
    /// returns them, so the name always names the raw bytes and never a count plus contents.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.raw(bytes);
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn hash(&mut self, value: Hash32) {
        self.bytes.extend_from_slice(value.as_bytes());
    }

    pub fn object(&mut self, value: ObjectHash) {
        self.hash(value.0);
    }

    pub fn hash_list(&mut self, values: &[ObjectHash]) {
        self.u32(record_count(values.len()));
        for value in values {
            self.hash(value.0);
        }
    }

    pub fn symbol(&mut self, value: SymbolHash) {
        self.hash(value.0);
    }

    pub fn text(&mut self, value: &str) {
        self.u32(record_count(value.len()));
        self.bytes.extend_from_slice(value.as_bytes());
    }

    pub fn symbol_list(&mut self, values: &[SymbolHash]) {
        self.u32(record_count(values.len()));
        for value in values {
            self.symbol(*value);
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    pub fn u8(&mut self) -> Result<u8> {
        let value = *self
            .bytes
            .get(self.position)
            .context("unexpected end of record")?;
        self.position += 1;
        Ok(value)
    }

    pub fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes(bytes.try_into().expect("four bytes")))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
    }

    pub fn hash(&mut self) -> Result<Hash32> {
        let bytes = self.take(32)?;
        Ok(Hash32::from_bytes(
            bytes.try_into().expect("thirty-two bytes"),
        ))
    }

    /// Read the next `len` bytes and return them: the raw bytes, not a count followed by
    /// that many bytes. This is the counterpart of [`Writer::raw`].
    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        self.take(len)
    }

    pub fn symbol(&mut self) -> Result<SymbolHash> {
        Ok(SymbolHash(self.hash()?))
    }

    pub fn object(&mut self) -> Result<ObjectHash> {
        Ok(ObjectHash(self.hash()?))
    }

    /// Element count of a list, validated against the bytes that are left by
    /// [`checked_count`].
    pub fn bounded_count(&mut self, element_len: usize) -> Result<usize> {
        let count = self.u32()?;
        checked_count(count, element_len, self.remaining())
    }

    pub fn hash_list(&mut self) -> Result<Vec<ObjectHash>> {
        let count = self.bounded_count(32)?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(ObjectHash(self.hash()?));
        }
        Ok(values)
    }

    pub fn text(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        Ok(std::str::from_utf8(bytes)?.to_owned())
    }

    pub fn symbol_list(&mut self) -> Result<Vec<SymbolHash>> {
        let count = self.bounded_count(32)?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.symbol()?);
        }
        Ok(values)
    }

    pub fn finish(&self) -> Result<()> {
        if self.remaining() != 0 {
            bail!("trailing bytes in record");
        }
        Ok(())
    }

    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(len)
            .context("record length overflow")?;
        let bytes = self
            .bytes
            .get(self.position..end)
            .context("unexpected end of record")?;
        self.position = end;
        Ok(bytes)
    }
}

/// The element count a record writes for `len` elements or bytes.
///
/// A count is written in 32 bits, and the read side refuses a count larger than the
/// bytes that are left ([`checked_count`]). A length that does not fit in a count
/// therefore cannot be written as one: it would store a record whose count says less
/// than its contents, which no reader can decode, so it fails here instead of being
/// written as a number that truncates the value.
pub(crate) fn record_count(len: usize) -> u32 {
    u32::try_from(len).expect("a record holds fewer than 2^32 elements")
}

/// Element count of a list, validated against the bytes that are left.
///
/// Record contents reach the repository from other repositories, so a count is never
/// trusted as a capacity: `count` elements of `element_len` bytes each have to fit in
/// what remains of the record. A corrupted or hostile count therefore fails the read
/// instead of reserving memory for elements that cannot exist. This is the one answer
/// both record readers use ([`Reader::bounded_count`] and
/// [`crate::data::InputObject::bounded_count`]).
pub(crate) fn checked_count(count: u32, element_len: usize, remaining: usize) -> Result<usize> {
    let count = count as usize;
    let capacity = remaining / element_len.max(1);
    if count > capacity {
        bail!("list length {count} exceeds the {remaining} bytes that are left");
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_round_trip() {
        let symbols = [
            SymbolHash(Hash32::sha256(b"a")),
            SymbolHash(Hash32::sha256(b"b")),
        ];
        let objects = [ObjectHash(Hash32::sha256(b"a"))];
        let mut writer = Writer::new();
        writer.symbol_list(&symbols);
        writer.hash_list(&objects);
        let bytes = writer.finish();

        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.symbol_list().unwrap(), symbols);
        assert_eq!(reader.hash_list().unwrap(), objects);
        reader.finish().unwrap();
    }

    /// A count that the remaining bytes cannot hold must fail the read before it
    /// becomes a capacity: records reach the repository from other repositories.
    #[test]
    fn lists_reject_a_count_beyond_the_remaining_bytes() {
        let mut writer = Writer::new();
        writer.u32(u32::MAX);
        writer.hash(Hash32::sha256(b"only"));
        let bytes = writer.finish();

        for result in [
            Reader::new(&bytes).hash_list().map(|values| values.len()),
            Reader::new(&bytes).symbol_list().map(|values| values.len()),
        ] {
            let error = result.unwrap_err();
            assert!(error.to_string().contains("exceeds"), "{error}");
        }
    }
}
