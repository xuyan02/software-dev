#[derive(Debug, thiserror::Error)]
pub enum ValueError {
    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("number is not finite")]
    NonFiniteNumber,

    /// A JSON integer outside `i64`. `Value` stores integers as `i64`, so the
    /// only lossless answers are an error or a wider integer type; rounding the
    /// value into an `f64` loses both digits and type.
    #[error("integer {0} is outside the range this value can represent")]
    IntegerOutOfRange(u64),

    /// A value nested deeper than [`crate::MAX_DEPTH`].
    ///
    /// `from_json`/`to_json` drive the heap pointers of this type recursively, and
    /// a stack overflow is a process abort rather than an error a caller can
    /// handle. The depth of a value built through JSON is therefore bounded here,
    /// at the persistence boundary, instead of trusting the input.
    #[error("value is nested deeper than {0} levels")]
    TooDeep(usize),
}
