//! Equality and hashing are one contract, so they share one view of a value.
//!
//! [`KindRef`] hides the shorthands the representation uses internally (a small integer
//! against a heap `Int64`, an integer against an integral `Float`) so that both traits see
//! the same value semantics the `as_*` accessors report.

use super::{HeapKind, Object, Value, f64_to_i64_exact};

/// Borrowed view of a value's logical kind.
///
/// Equality and hashing work on this view so that the two shorthands the type
/// uses internally (SMI vs. heap `Int64`, `integer` vs. integral `Float`) are
/// invisible to callers: `PartialEq` follows the same value semantics as the
/// `as_*` accessors, and `Hash` follows `PartialEq`.
enum KindRef<'a> {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    String(&'a str),
    Array(&'a [Value]),
    Object(&'a Object),
}

impl Value {
    fn kind_ref(&self) -> KindRef<'_> {
        if self.is_null() {
            return KindRef::Null;
        }
        if let Some(value) = self.as_bool() {
            return KindRef::Bool(value);
        }
        if self.is_smi() {
            return KindRef::Integer((self.0 as i64) >> 1);
        }
        match self.heap_kind().expect("non-special value has a kind") {
            HeapKind::Int64(value) => KindRef::Integer(*value),
            HeapKind::Float(value) => KindRef::Float(*value),
            HeapKind::String(value) => KindRef::String(value.as_ref()),
            HeapKind::Array(values) => KindRef::Array(values.as_slice()),
            HeapKind::Object(object) => KindRef::Object(object),
        }
    }
}

/// Two numbers are equal when they denote the same value: integers and
/// integral floats compare through `i64` when both fit, floats compare
/// numerically, and NaN equals NaN so that `Eq` stays reflexive.
fn numbers_equal(left: KindRef<'_>, right: KindRef<'_>) -> bool {
    match (left, right) {
        (KindRef::Integer(left), KindRef::Integer(right)) => left == right,
        (KindRef::Float(left), KindRef::Float(right)) => {
            if left.is_nan() || right.is_nan() {
                left.to_bits() == right.to_bits()
            } else {
                left == right
            }
        }
        (KindRef::Integer(integer), KindRef::Float(float))
        | (KindRef::Float(float), KindRef::Integer(integer)) => {
            if float.is_nan() {
                return false;
            }
            // Only exact conversions make an integer and a float the same number.
            // A fallback `float == integer as f64` looked equal for integers above
            // 2^53 (`i64::MAX` and `2^63` compare equal that way), which broke
            // transitivity of `Eq` and disagreed with `Hash`, so it is not used.
            f64_to_i64_exact(float) == Some(integer)
        }
        _ => false,
    }
}

impl PartialEq for Value {
    /// Structural (value) equality. Two separately allocated strings, arrays or
    /// objects are equal when their contents are equal; integers and integral
    /// floats denoting the same number are equal, as the `as_*` accessors read
    /// them.
    ///
    /// Equality ignores how a number is represented, and the JSON boundary keeps
    /// the representation: [`crate::Value::from_json`] stores an integral JSON float
    /// as a float so that `to_json` can reproduce it. Equal values can therefore
    /// write different JSON (`1` and `1.0` are one value here and two numbers
    /// there). That is what lets a `Value` be a content key in maps and sets - one
    /// key for the one number - and it means the key kept for equal values decides
    /// what is written: a map keeps the key it stored first, and writing that key
    /// emits its representation.
    fn eq(&self, other: &Self) -> bool {
        if self.0 == other.0 {
            return true;
        }

        match (self.kind_ref(), other.kind_ref()) {
            (KindRef::Null, KindRef::Null) => true,
            (KindRef::Bool(left), KindRef::Bool(right)) => left == right,
            (KindRef::String(left), KindRef::String(right)) => left == right,
            (KindRef::Array(left), KindRef::Array(right)) => left == right,
            (KindRef::Object(left), KindRef::Object(right)) => objects_equal(left, right),
            (left @ (KindRef::Integer(_) | KindRef::Float(_)), right) => numbers_equal(left, right),
            _ => false,
        }
    }
}

impl Eq for Value {}

fn objects_equal(left: &Object, right: &Object) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .all(|(key, value)| right.get(key).is_some_and(|other| value == other))
}

impl std::hash::Hash for Value {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        use std::hash::Hasher;

        match self.kind_ref() {
            KindRef::Null => 0u8.hash(state),
            KindRef::Bool(value) => {
                1u8.hash(state);
                value.hash(state);
            }
            KindRef::Integer(value) => {
                2u8.hash(state);
                value.hash(state);
            }
            KindRef::Float(value) => {
                // Keep `Hash` consistent with `PartialEq`: integral floats hash
                // like the integer they equal; NaN hashes by bits.
                2u8.hash(state);
                match f64_to_i64_exact(value) {
                    Some(integer) => integer.hash(state),
                    // Everything else - NaN included - hashes by bits: an integral float hashes
                    // as the integer it equals, and every other float (including a NaN) as the
                    // bytes `PartialEq` compares.
                    None => value.to_bits().hash(state),
                }
            }
            KindRef::String(value) => {
                3u8.hash(state);
                value.hash(state);
            }
            KindRef::Array(values) => {
                4u8.hash(state);
                values.len().hash(state);
                for value in values {
                    value.hash(state);
                }
            }
            KindRef::Object(object) => {
                // Object entry order is not part of a value's identity, so the
                // per-entry hashes are combined order-independently.
                5u8.hash(state);
                object.len().hash(state);
                let mut combined: u64 = 0;
                for (key, value) in object.iter() {
                    let mut entry = std::collections::hash_map::DefaultHasher::new();
                    key.hash(&mut entry);
                    value.hash(&mut entry);
                    combined = combined.wrapping_add(entry.finish());
                }
                combined.hash(state);
            }
        }
    }
}
