use anyhow::Result;

use crate::hash::{Hash32, ObjectHash, SymbolHash};
use crate::object::ObjectKind;
use crate::source::{SourcePath, SourceSpan};

/// A typed reader over one stored object record.
///
/// The store consumes its own record envelope and supplies `version` and
/// `kind`. Magic, if the backend uses one, is private to the store: loose
/// files have a magic, while pack entries do not. The codec then reads only
/// object fields; it never sees raw record bytes or magic.
pub trait InputObject {
    /// The record version the backend read from the envelope (the store owns it, the codec
    /// only asks).
    fn version(&self) -> u8;
    /// The object kind the backend read from the envelope, which decides how the codec
    /// reads the fields that follow.
    fn kind(&self) -> ObjectKind;
    /// How many bytes of the record are still unread.
    ///
    /// [`Self::bounded_count`] uses it to refuse a count the remaining bytes cannot hold;
    /// it is the same number a [`crate::codec::Reader`] would answer.
    fn remaining(&self) -> usize;

    fn u8(&mut self) -> Result<u8>;
    fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }
    fn u16(&mut self) -> Result<u16>;
    fn u32(&mut self) -> Result<u32>;
    fn u64(&mut self) -> Result<u64>;
    fn u128(&mut self) -> Result<u128>;
    fn i8(&mut self) -> Result<i8>;
    fn i16(&mut self) -> Result<i16>;
    fn i32(&mut self) -> Result<i32>;
    fn i64(&mut self) -> Result<i64>;
    fn i128(&mut self) -> Result<i128>;
    fn f32(&mut self) -> Result<f32>;
    fn f64(&mut self) -> Result<f64>;

    fn hash(&mut self) -> Result<Hash32>;
    fn object(&mut self) -> Result<ObjectHash>;
    fn symbol(&mut self) -> Result<SymbolHash>;
    fn text(&mut self) -> Result<String>;
    fn objects(&mut self) -> Result<Vec<ObjectHash>>;
    fn symbols(&mut self) -> Result<Vec<SymbolHash>>;

    /// Element count of a list, validated against the bytes that are left.
    ///
    /// Records reach the repository from other repositories, so a count is never
    /// trusted as a capacity. The rule is [`crate::codec::checked_count`], the same
    /// one a loose record read by a [`crate::codec::Reader`] goes through: two
    /// answers for one trust boundary would let a hardening of one path miss the
    /// other.
    fn bounded_count(&mut self, element_len: usize) -> Result<usize> {
        let count = self.u32()?;
        crate::codec::checked_count(count, element_len, self.remaining())
    }

    fn source_path(&mut self) -> Result<SourcePath> {
        Ok(SourcePath {
            path: self.symbol()?,
        })
    }

    fn source_span(&mut self) -> Result<SourceSpan> {
        Ok(SourceSpan {
            path: self.symbol()?,
            start: self.u32()?,
            end: self.u32()?,
        })
    }

    /// Called once the codec has read every field of the record.
    ///
    /// Like [`crate::codec::Reader::finish`], an implementation must refuse a record that
    /// still has bytes left: a record with a tail is not the record its name was computed
    /// from, and accepting it here while the `Reader` path rejects the same bytes would give
    /// one record two answers depending on the store that read it.
    fn finish(&self) -> Result<()>;
}

/// A typed writer for one stored object record.
///
/// The codec writes only object fields. `commit` adds whatever envelope the
/// backend needs, including a loose-file magic when applicable, and then decides
/// the record's name from the bytes it is about to publish - the name is an
/// output of `commit`, never an input supplied by the codec or its caller.
///
/// The version a codec writes is not free either: it is the layout version
/// `object::object_version` names for [`Self::kind`], because a record's name is
/// computed from its kind and version, and every codec's `save` refuses any other
/// version (`ensure_writing_version`). A version is the field layout, not a value
/// the caller picks.
pub trait OutputObject {
    /// The record version to write into the envelope.
    ///
    /// It must equal the layout version `object::object_version` names for
    /// [`Self::kind`]: every codec's `save` rejects any other version, since the
    /// version is part of what the record's name and its reader's field layout
    /// are derived from.
    fn version(&self) -> u8;
    /// The object kind to write into the envelope; it is also what decides the version
    /// [`Self::version`] has to return, since a record's name is computed from it.
    fn kind(&self) -> ObjectKind;

    fn u8(&mut self, value: u8);
    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }
    fn u16(&mut self, value: u16);
    fn u32(&mut self, value: u32);
    fn u64(&mut self, value: u64);
    fn u128(&mut self, value: u128);
    fn i8(&mut self, value: i8);
    fn i16(&mut self, value: i16);
    fn i32(&mut self, value: i32);
    fn i64(&mut self, value: i64);
    fn i128(&mut self, value: i128);
    fn f32(&mut self, value: f32);
    fn f64(&mut self, value: f64);

    fn hash(&mut self, value: Hash32);
    fn object(&mut self, value: ObjectHash);
    fn symbol(&mut self, value: SymbolHash);
    fn text(&mut self, value: &str);
    fn objects(&mut self, values: &[ObjectHash]);
    fn symbols(&mut self, values: &[SymbolHash]);

    fn source_path(&mut self, value: SourcePath) {
        self.symbol(value.path);
    }

    fn source_span(&mut self, value: SourceSpan) {
        self.symbol(value.path);
        self.u32(value.start);
        self.u32(value.end);
    }

    /// Publish the finished record and answer the name it is stored under.
    ///
    /// The name is decided by the bytes that were written and not stated by the caller: a
    /// record is content addressed, so a name the caller computed separately could disagree
    /// with the bytes it names - and every caller would have to keep the field list of a
    /// codec's `save` and of its own name computation in step by hand. They have disagreed
    /// before (`RequirementStory::save` wrote a filtered list under the name of the unfiltered
    /// one), and such a record is not published with an error but simply stops being
    /// content addressed, with the symptom surfacing far from the codec
    /// ([`crate::store::object_record_name`] is the one function that turns record bytes into
    /// a name). An implementation hashes the record it is about to publish and stores it
    /// under that name; a writer that keeps no record (the symbol collector) publishes
    /// nothing and answers [`ObjectHash::ZERO`].
    fn commit(self: Box<Self>) -> Result<ObjectHash>;
}
