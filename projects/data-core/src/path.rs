use crate::ValueError;
use std::fmt;

/// A compiled path through objects and arrays.
///
/// Syntax: dot-separated segments. Numeric segments address array elements.
///
/// ```text
/// task.title
/// nodes.load.output.items.0
/// ```
///
/// `parse` is deliberately strict: a segment must be an ASCII identifier
/// (`[A-Za-z_][A-Za-z0-9_]*`) or an all-digit index, and an all-digit segment is
/// always an array index. Keys that do not fit that grammar (`user-name`,
/// `$ref`, `中文`, keys containing `.`, or numeric object keys such as `"0"`)
/// cannot be expressed through `parse`; use [`Path::from_segments`] /
/// [`Path::key`] for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    segments: Box<[PathSegment]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Key(Box<str>),
    Index(usize),
}

impl Path {
    pub fn parse(input: &str) -> Result<Self, ValueError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(ValueError::InvalidPath(input.to_owned()));
        }

        let mut segments = Vec::new();
        for raw in input.split('.') {
            let raw = raw.trim();
            if raw.is_empty() {
                return Err(ValueError::InvalidPath(input.to_owned()));
            }

            if raw.bytes().all(|byte| byte.is_ascii_digit()) {
                let index = raw
                    .parse::<usize>()
                    .map_err(|_| ValueError::InvalidPath(input.to_owned()))?;
                segments.push(PathSegment::Index(index));
            } else if is_identifier(raw) {
                segments.push(PathSegment::Key(raw.into()));
            } else {
                return Err(ValueError::InvalidPath(input.to_owned()));
            }
        }

        Ok(Self {
            segments: segments.into_boxed_slice(),
        })
    }

    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }

    /// Build a path from explicit segments.
    ///
    /// `parse` only accepts ASCII identifiers and numeric indices, so this is
    /// the only way to address keys such as `user-name`, `$ref`, `中文` or a key
    /// that happens to be all digits (`Path::key("0")` reads the object key
    /// `"0"`; `Path::parse("0")` reads array element 0).
    pub fn from_segments(segments: impl IntoIterator<Item = PathSegment>) -> Self {
        Self {
            segments: segments.into_iter().collect::<Vec<_>>().into_boxed_slice(),
        }
    }

    /// A one-segment path that addresses an object key literally.
    pub fn key(key: impl Into<Box<str>>) -> Self {
        Self::from_segments([PathSegment::Key(key.into())])
    }

    /// Append a segment, returning a new path.
    pub fn join(self, segment: PathSegment) -> Self {
        let mut segments = self.segments.into_vec();
        segments.push(segment);
        Self {
            segments: segments.into_boxed_slice(),
        }
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                f.write_str(".")?;
            }
            match segment {
                PathSegment::Key(key) => f.write_str(key)?,
                PathSegment::Index(index) => write!(f, "{index}")?,
            }
        }
        Ok(())
    }
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }

    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}
