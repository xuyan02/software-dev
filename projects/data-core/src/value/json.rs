//! JSON is the boundary this crate serialises through.
//!
//! Both directions carry a depth bound ([`super::MAX_DEPTH`]): a value nested deeper
//! than that is refused with [`super::ValueError::TooDeep`] instead of recursing until
//! the stack overflows, which is an abort rather than an error a caller could handle.

use serde_json::{Map, Number, Value as JsonValue};

use super::{HeapKind, MAX_DEPTH, Object, Value};
use crate::ValueError;

impl Value {
    /// The JSON form of this value.
    ///
    /// Fails for a value nested deeper than [`MAX_DEPTH`], which is the bound that
    /// keeps the recursion in this method and in [`Value::from_json`] from ending
    /// in a stack overflow (an abort, not an error a caller can handle).
    pub fn to_json(&self) -> Result<JsonValue, ValueError> {
        self.to_json_at(0)
    }

    fn to_json_at(&self, depth: usize) -> Result<JsonValue, ValueError> {
        if depth > MAX_DEPTH {
            return Err(ValueError::TooDeep(MAX_DEPTH));
        }
        if self.is_null() {
            return Ok(JsonValue::Null);
        }
        if let Some(value) = self.as_bool() {
            return Ok(JsonValue::Bool(value));
        }
        if let Some(value) = self.integer_value() {
            return Ok(JsonValue::Number(value.into()));
        }
        if let Some(value) = self.finite_float_value() {
            return Ok(JsonValue::Number(
                Number::from_f64(value).expect("finite float"),
            ));
        }

        match self.heap_kind().expect("non-scalar value has a kind") {
            HeapKind::Float(_) => Err(ValueError::NonFiniteNumber),
            HeapKind::Int64(_) => unreachable!("integer values handled above"),
            HeapKind::String(value) => Ok(JsonValue::String(value.to_string())),
            HeapKind::Array(values) => {
                let values = values
                    .iter()
                    .map(|value| value.to_json_at(depth + 1))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(JsonValue::Array(values))
            }
            HeapKind::Object(object) => {
                let mut map = Map::new();
                for (key, value) in object.iter() {
                    map.insert(key.to_string(), value.to_json_at(depth + 1)?);
                }
                Ok(JsonValue::Object(map))
            }
        }
    }

    /// Build a value from its JSON form.
    ///
    /// Fails for input nested deeper than [`MAX_DEPTH`]; see [`Value::to_json`].
    pub fn from_json(value: &JsonValue) -> Result<Value, ValueError> {
        Self::from_json_at(value, 0)
    }

    fn from_json_at(value: &JsonValue, depth: usize) -> Result<Value, ValueError> {
        if depth > MAX_DEPTH {
            return Err(ValueError::TooDeep(MAX_DEPTH));
        }
        match value {
            JsonValue::Null => Ok(Value::null()),
            JsonValue::Bool(value) => Ok(Value::bool(*value)),
            JsonValue::Number(number) => {
                if let Some(value) = number.as_i64() {
                    return Ok(Value::integer(value));
                }
                if let Some(value) = number.as_u64() {
                    return match i64::try_from(value) {
                        Ok(value) => Ok(Value::integer(value)),
                        // Turning it into an `f64` silently rounded the number and
                        // changed its type, so `to_json` could never reproduce the
                        // input. `from_json` is the persistence boundary for this
                        // crate (`template-core`, Arche JSON fields), so an integer
                        // that does not fit is an error, not another number.
                        Err(_) => Err(ValueError::IntegerOutOfRange(value)),
                    };
                }
                if let Some(value) = number.as_f64() {
                    return Ok(Value::number(value));
                }
                Err(ValueError::NonFiniteNumber)
            }
            JsonValue::String(value) => Ok(Value::string(value.as_str())),
            JsonValue::Array(values) => {
                let values = values
                    .iter()
                    .map(|value| Value::from_json_at(value, depth + 1))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Value::array(values))
            }
            JsonValue::Object(map) => {
                let mut object = Object::new();
                for (key, value) in map {
                    object.set(key.as_str(), Value::from_json_at(value, depth + 1)?);
                }
                Ok(Value::object(object))
            }
        }
    }
}
