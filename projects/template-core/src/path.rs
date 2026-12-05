use crate::scope::{EvalError, Scope};
use data_core::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    root: String,
    segments: Vec<Segment>,
}

impl Path {
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            segments: Vec::new(),
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn push_key(&mut self, key: impl Into<String>) {
        self.segments.push(Segment::Key(key.into()));
    }

    pub fn push_index(&mut self, index: usize) {
        self.segments.push(Segment::Index(index));
    }

    pub fn eval<'a>(&self, scope: &'a Scope) -> Result<&'a Value, EvalError> {
        let mut value = scope
            .lookup(&self.root)
            .ok_or_else(|| EvalError::new(format!("unknown root `{}`", self.root)))?;

        for segment in &self.segments {
            value = match segment {
                Segment::Key(key) => value
                    .as_object()
                    .and_then(|object| object.get(key))
                    .ok_or_else(|| {
                        EvalError::new(format!("path `{self}` does not contain key `{key}`"))
                    })?,
                Segment::Index(index) => value
                    .as_array()
                    .and_then(|items| items.get(*index))
                    .ok_or_else(|| {
                        EvalError::new(format!("path `{self}` does not contain index {index}"))
                    })?,
            };
        }

        Ok(value)
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.root)?;

        for segment in &self.segments {
            match segment {
                Segment::Key(key) => write!(formatter, ".{key}")?,
                Segment::Index(index) => write!(formatter, "[{index}]")?,
            }
        }

        Ok(())
    }
}
