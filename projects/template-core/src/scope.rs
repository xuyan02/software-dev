use crate::VariableSet;
use data_core::Value;
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct EvalError(pub String);

impl EvalError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Scope {
    roots: HashMap<String, Value>,
    locals: Vec<HashMap<String, Value>>,
}

impl Scope {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_root(&mut self, name: impl Into<String>, value: Value) {
        self.roots.insert(name.into(), value);
    }

    pub fn push_local(&mut self, name: impl Into<String>, value: Value) {
        let mut frame = HashMap::new();
        frame.insert(name.into(), value);
        self.locals.push(frame);
    }

    pub fn pop_local(&mut self) {
        self.locals.pop();
    }

    pub fn lookup(&self, name: &str) -> Option<&Value> {
        for frame in self.locals.iter().rev() {
            if let Some(value) = frame.get(name) {
                return Some(value);
            }
        }

        self.roots.get(name)
    }
}

impl VariableSet for Scope {
    fn get(&self, name: &str) -> Option<Value> {
        self.lookup(name).cloned()
    }
}
