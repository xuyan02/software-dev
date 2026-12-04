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
}
