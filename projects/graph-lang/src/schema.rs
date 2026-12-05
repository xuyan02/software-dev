//! Schema definitions and the restricted JSON-Schema-style validator.

use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;

pub type SchemaId = String;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub pointer: String,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("invalid schema name `{0}`: expected dotted lowercase with at least two segments")]
    InvalidName(String),

    #[error("reserved schema name `{0}`")]
    ReservedName(String),

    #[error("invalid schema body: {0}")]
    Parse(String),

    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct SchemaDef {
    pub name: SchemaId,
    pub schema: Value,
    pub validator: Validator,
}

impl SchemaDef {
    pub fn parse(name: impl Into<String>, body: &str) -> Result<Self, SchemaError> {
        let name = name.into();
        validate_schema_name(&name)?;

        if name.starts_with("lang.") {
            return Err(SchemaError::ReservedName(name));
        }

        let schema = parse_jsonc_object(body)?;
        let validator = Validator::compile(&schema)?;

        Ok(Self {
            name,
            schema,
            validator,
        })
    }

    pub fn preset(name: &str) -> Option<Self> {
        let (schema, validator) = match name {
            "lang.boolean" => (
                serde_json::json!({ "type": "boolean" }),
                ValidatorKind::Bool,
            ),
            "lang.integer" => (
                serde_json::json!({ "type": "integer" }),
                ValidatorKind::Integer(NumberRule::default()),
            ),
            "lang.number" => (
                serde_json::json!({ "type": "number" }),
                ValidatorKind::Number(NumberRule::default()),
            ),
            "lang.string" => (
                serde_json::json!({ "type": "string" }),
                ValidatorKind::String(StringRule::default()),
            ),
            _ => return None,
        };

        Some(Self {
            name: name.to_owned(),
            schema,
            validator: Validator { kind: validator },
        })
    }

    pub fn validate(&self, value: &Value) -> Result<(), ValidationError> {
        self.validator.validate(value)
    }
}

pub fn validate_schema_name(name: &str) -> Result<(), SchemaError> {
    let parts: Vec<&str> = name.split('.').collect();

    if parts.len() < 2 {
        return Err(SchemaError::InvalidName(name.to_owned()));
    }

    for part in parts {
        if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_lowercase()) {
            return Err(SchemaError::InvalidName(name.to_owned()));
        }
    }

    Ok(())
}

#[derive(Debug, Clone)]
pub struct Validator {
    kind: ValidatorKind,
}

impl Validator {
    pub fn compile(schema: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            kind: compile_validator(schema)?,
        })
    }

    pub fn validate(&self, value: &Value) -> Result<(), ValidationError> {
        self.kind.validate(value, "")
    }
}

#[derive(Debug, Clone)]
enum ValidatorKind {
    Bool,
    Integer(NumberRule),
    Number(NumberRule),
    String(StringRule),
    Array(ArrayRule),
    Object(ObjectRule),
    All(Vec<ValidatorKind>),
    AnyOf(Vec<ValidatorKind>),
    OneOf(Vec<ValidatorKind>),
    Enum(Vec<Value>),
    Const(Value),
}

impl ValidatorKind {
    fn validate(&self, value: &Value, pointer: &str) -> Result<(), ValidationError> {
        match self {
            Self::Bool => {
                if value.is_boolean() {
                    Ok(())
                } else {
                    Err(error(pointer, "expected boolean"))
                }
            }
            Self::Integer(rule) => {
                if !is_integer(value) {
                    return Err(error(pointer, "expected integer"));
                }
                rule.validate(value, pointer)
            }
            Self::Number(rule) => {
                if !value.is_number() {
                    return Err(error(pointer, "expected number"));
                }
                rule.validate(value, pointer)
            }
            Self::String(rule) => {
                let text = value
                    .as_str()
                    .ok_or_else(|| error(pointer, "expected string"))?;

                if let Some(min) = rule.min_length {
                    let len = text.chars().count();
                    if len < min {
                        return Err(error(
                            pointer,
                            format!("expected at least {min} characters, got {len}"),
                        ));
                    }
                }

                if let Some(max) = rule.max_length {
                    let len = text.chars().count();
                    if len > max {
                        return Err(error(
                            pointer,
                            format!("expected at most {max} characters, got {len}"),
                        ));
                    }
                }

                if let Some(pattern) = &rule.pattern {
                    if !pattern.is_match(text) {
                        return Err(error(
                            pointer,
                            format!("does not match pattern `{}`", pattern.as_str()),
                        ));
                    }
                }

                Ok(())
            }
            Self::Array(rule) => rule.validate(value, pointer),
            Self::Object(rule) => rule.validate(value, pointer),
            Self::All(items) => {
                for item in items {
                    item.validate(value, pointer)?;
                }
                Ok(())
            }
            Self::AnyOf(items) => {
                for item in items {
                    if item.validate(value, pointer).is_ok() {
                        return Ok(());
                    }
                }
                Err(error(pointer, "does not match anyOf"))
            }
            Self::OneOf(items) => {
                let mut matches = 0usize;
                for item in items {
                    if item.validate(value, pointer).is_ok() {
                        matches += 1;
                    }
                }
                if matches == 1 {
                    Ok(())
                } else {
                    Err(error(
                        pointer,
                        format!("expected exactly one oneOf match, got {matches}"),
                    ))
                }
            }
            Self::Enum(values) => {
                if values.iter().any(|candidate| candidate == value) {
                    Ok(())
                } else {
                    Err(error(pointer, "value is not in enum"))
                }
            }
            Self::Const(expected) => {
                if expected == value {
                    Ok(())
                } else {
                    Err(error(pointer, "value does not match const"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct NumberRule {
    minimum: Option<f64>,
    maximum: Option<f64>,
    exclusive_minimum: Option<f64>,
    exclusive_maximum: Option<f64>,
}

impl NumberRule {
    fn validate(&self, value: &Value, pointer: &str) -> Result<(), ValidationError> {
        let number = value
            .as_f64()
            .ok_or_else(|| error(pointer, "expected number"))?;

        if let Some(min) = self.minimum {
            if number < min {
                return Err(error(
                    pointer,
                    format!("expected number >= {min}, got {number}"),
                ));
            }
        }
        if let Some(max) = self.maximum {
            if number > max {
                return Err(error(
                    pointer,
                    format!("expected number <= {max}, got {number}"),
                ));
            }
        }
        if let Some(min) = self.exclusive_minimum {
            if number <= min {
                return Err(error(
                    pointer,
                    format!("expected number > {min}, got {number}"),
                ));
            }
        }
        if let Some(max) = self.exclusive_maximum {
            if number >= max {
                return Err(error(
                    pointer,
                    format!("expected number < {max}, got {number}"),
                ));
            }
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
struct StringRule {
    min_length: Option<usize>,
    max_length: Option<usize>,
    pattern: Option<Regex>,
}

#[derive(Debug, Clone, Default)]
struct ArrayRule {
    prefix_items: Vec<ValidatorKind>,
    items: Option<Box<ValidatorKind>>,
    min_items: Option<usize>,
    max_items: Option<usize>,
    unique_items: bool,
}

impl ArrayRule {
    fn validate(&self, value: &Value, pointer: &str) -> Result<(), ValidationError> {
        let items = value
            .as_array()
            .ok_or_else(|| error(pointer, "expected array"))?;

        if let Some(min) = self.min_items {
            if items.len() < min {
                return Err(error(
                    pointer,
                    format!("expected at least {min} items, got {}", items.len()),
                ));
            }
        }
        if let Some(max) = self.max_items {
            if items.len() > max {
                return Err(error(
                    pointer,
                    format!("expected at most {max} items, got {}", items.len()),
                ));
            }
        }

        for (index, item) in items.iter().enumerate() {
            let child = format!("{pointer}/{index}");

            if let Some(schema) = self.prefix_items.get(index) {
                schema.validate(item, &child)?;
            } else if let Some(schema) = &self.items {
                schema.validate(item, &child)?;
            }
        }

        if self.unique_items {
            for (index, item) in items.iter().enumerate() {
                for other in items.iter().skip(index + 1) {
                    if item == other {
                        return Err(error(&format!("{pointer}/{index}"), "duplicate array item"));
                    }
                }
            }
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
struct ObjectRule {
    properties: HashMap<String, ValidatorKind>,
    required: Vec<String>,
    patterns: Vec<(Regex, ValidatorKind)>,
    min_properties: Option<usize>,
    max_properties: Option<usize>,
}

impl ObjectRule {
    fn validate(&self, value: &Value, pointer: &str) -> Result<(), ValidationError> {
        let object = value
            .as_object()
            .ok_or_else(|| error(pointer, "expected object"))?;

        if let Some(min) = self.min_properties {
            if object.len() < min {
                return Err(error(
                    pointer,
                    format!("expected at least {min} properties, got {}", object.len()),
                ));
            }
        }
        if let Some(max) = self.max_properties {
            if object.len() > max {
                return Err(error(
                    pointer,
                    format!("expected at most {max} properties, got {}", object.len()),
                ));
            }
        }

        for required in &self.required {
            if !object.contains_key(required) {
                return Err(error(
                    pointer,
                    format!("missing required property `{required}`"),
                ));
            }
        }

        for (key, item) in object {
            let child = child_pointer(pointer, key);
            let mut matched = false;

            if let Some(schema) = self.properties.get(key) {
                schema.validate(item, &child)?;
                matched = true;
            }

            for (pattern, schema) in &self.patterns {
                if pattern.is_match(key) {
                    schema.validate(item, &child)?;
                    matched = true;
                }
            }

            if !matched {
                return Err(error(&child, "property is not allowed"));
            }
        }

        Ok(())
    }
}

fn compile_validator(schema: &Value) -> Result<ValidatorKind, SchemaError> {
    let object = schema
        .as_object()
        .ok_or_else(|| invalid("schema must be an object"))?;

    check_keywords(object)?;

    let mut validators = Vec::new();

    if let Some(type_value) = object.get("type") {
        let types = parse_types(type_value)?;
        let mut type_validators = Vec::new();

        for ty in types {
            type_validators.push(compile_type(ty, object)?);
        }

        if type_validators.len() == 1 {
            validators.push(type_validators.remove(0));
        } else {
            validators.push(ValidatorKind::AnyOf(type_validators));
        }
    } else if !object.contains_key("allOf")
        && !object.contains_key("anyOf")
        && !object.contains_key("oneOf")
        && !object.contains_key("enum")
        && !object.contains_key("const")
    {
        return Err(invalid(
            "schema must declare type, const, enum, allOf, anyOf, or oneOf",
        ));
    }

    if let Some(value) = object.get("allOf") {
        validators.push(ValidatorKind::All(compile_list(value, "allOf")?));
    }
    if let Some(value) = object.get("anyOf") {
        validators.push(ValidatorKind::AnyOf(compile_list(value, "anyOf")?));
    }
    if let Some(value) = object.get("oneOf") {
        validators.push(ValidatorKind::OneOf(compile_list(value, "oneOf")?));
    }
    if let Some(value) = object.get("enum") {
        validators.push(ValidatorKind::Enum(parse_enum(value)?));
    }
    if let Some(value) = object.get("const") {
        if value.is_null() {
            return Err(invalid("null is not allowed in const"));
        }
        validators.push(ValidatorKind::Const(value.clone()));
    }

    match validators.len() {
        0 => Err(invalid("schema has no validators")),
        1 => Ok(validators.remove(0)),
        _ => Ok(ValidatorKind::All(validators)),
    }
}

fn compile_type(ty: &str, object: &Map<String, Value>) -> Result<ValidatorKind, SchemaError> {
    match ty {
        "object" => compile_object(object),
        "array" => compile_array(object),
        "string" => compile_string(object),
        "integer" => compile_number(object, true),
        "number" => compile_number(object, false),
        "boolean" => Ok(ValidatorKind::Bool),
        "null" => Err(invalid("null is not a type")),
        other => Err(invalid(format!("unknown type `{other}`"))),
    }
}

fn compile_object(object: &Map<String, Value>) -> Result<ValidatorKind, SchemaError> {
    let mut properties = HashMap::new();
    let mut required = Vec::new();
    let mut patterns = Vec::new();

    if let Some(value) = object.get("properties") {
        let map = value
            .as_object()
            .ok_or_else(|| invalid("properties must be an object"))?;

        for (key, schema) in map {
            properties.insert(key.clone(), compile_validator(schema)?);
        }
    }

    if let Some(value) = object.get("required") {
        let items = value
            .as_array()
            .ok_or_else(|| invalid("required must be an array"))?;

        for item in items {
            let key = item
                .as_str()
                .ok_or_else(|| invalid("required must contain strings"))?;
            required.push(key.to_owned());
        }
    }

    if let Some(value) = object.get("patternProperties") {
        let map = value
            .as_object()
            .ok_or_else(|| invalid("patternProperties must be an object"))?;

        for (pattern, schema) in map {
            let regex = Regex::new(pattern)
                .map_err(|error| invalid(format!("invalid pattern `{pattern}`: {error}")))?;
            patterns.push((regex, compile_validator(schema)?));
        }
    }

    for key in &required {
        let declared = properties.contains_key(key)
            || patterns.iter().any(|(pattern, _)| pattern.is_match(key));

        if !declared {
            return Err(invalid(format!(
                "required property `{key}` is not allowed by properties or patternProperties"
            )));
        }
    }

    Ok(ValidatorKind::Object(ObjectRule {
        properties,
        required,
        patterns,
        min_properties: optional_usize(object, "minProperties")?,
        max_properties: optional_usize(object, "maxProperties")?,
    }))
}

fn compile_array(object: &Map<String, Value>) -> Result<ValidatorKind, SchemaError> {
    let mut prefix_items = Vec::new();

    if let Some(value) = object.get("prefixItems") {
        let items = value
            .as_array()
            .ok_or_else(|| invalid("prefixItems must be an array"))?;

        for item in items {
            prefix_items.push(compile_validator(item)?);
        }
    }

    let items = match object.get("items") {
        Some(value) => {
            if !value.is_object() {
                return Err(invalid("items must be a schema object"));
            }
            Some(Box::new(compile_validator(value)?))
        }
        None => None,
    };

    let unique_items = match object.get("uniqueItems") {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| invalid("uniqueItems must be a boolean"))?,
        None => false,
    };

    Ok(ValidatorKind::Array(ArrayRule {
        prefix_items,
        items,
        min_items: optional_usize(object, "minItems")?,
        max_items: optional_usize(object, "maxItems")?,
        unique_items,
    }))
}

fn compile_string(object: &Map<String, Value>) -> Result<ValidatorKind, SchemaError> {
    let pattern = match object.get("pattern") {
        Some(value) => {
            let source = value
                .as_str()
                .ok_or_else(|| invalid("pattern must be a string"))?;
            Some(
                Regex::new(source)
                    .map_err(|error| invalid(format!("invalid pattern `{source}`: {error}")))?,
            )
        }
        None => None,
    };

    Ok(ValidatorKind::String(StringRule {
        min_length: optional_usize(object, "minLength")?,
        max_length: optional_usize(object, "maxLength")?,
        pattern,
    }))
}

fn compile_number(
    object: &Map<String, Value>,
    integer: bool,
) -> Result<ValidatorKind, SchemaError> {
    let rule = NumberRule {
        minimum: optional_f64(object, "minimum")?,
        maximum: optional_f64(object, "maximum")?,
        exclusive_minimum: optional_f64(object, "exclusiveMinimum")?,
        exclusive_maximum: optional_f64(object, "exclusiveMaximum")?,
    };

    Ok(if integer {
        ValidatorKind::Integer(rule)
    } else {
        ValidatorKind::Number(rule)
    })
}

fn compile_list(value: &Value, keyword: &str) -> Result<Vec<ValidatorKind>, SchemaError> {
    let items = value
        .as_array()
        .ok_or_else(|| invalid(format!("{keyword} must be an array")))?;

    if items.is_empty() {
        return Err(invalid(format!("{keyword} must not be empty")));
    }

    items
        .iter()
        .map(compile_validator)
        .collect::<Result<Vec<_>, _>>()
}

fn parse_types(value: &Value) -> Result<Vec<&str>, SchemaError> {
    match value {
        Value::String(ty) => Ok(vec![ty.as_str()]),
        Value::Array(items) => {
            if items.is_empty() {
                return Err(invalid("type array must not be empty"));
            }

            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| invalid("type must be a string or an array of strings"))
                })
                .collect()
        }
        _ => Err(invalid("type must be a string or an array of strings")),
    }
}

fn parse_enum(value: &Value) -> Result<Vec<Value>, SchemaError> {
    let items = value
        .as_array()
        .ok_or_else(|| invalid("enum must be an array"))?;

    if items.is_empty() {
        return Err(invalid("enum must not be empty"));
    }
    if items.iter().any(Value::is_null) {
        return Err(invalid("null is not allowed in enum"));
    }

    Ok(items.clone())
}

fn optional_usize(object: &Map<String, Value>, key: &str) -> Result<Option<usize>, SchemaError> {
    match object.get(key) {
        Some(value) => {
            let number = value
                .as_u64()
                .ok_or_else(|| invalid(format!("{key} must be a non-negative integer")))?;
            usize::try_from(number)
                .map(Some)
                .map_err(|_| invalid(format!("{key} is too large")))
        }
        None => Ok(None),
    }
}

fn optional_f64(object: &Map<String, Value>, key: &str) -> Result<Option<f64>, SchemaError> {
    match object.get(key) {
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| invalid(format!("{key} must be a number"))),
        None => Ok(None),
    }
}

fn check_keywords(object: &Map<String, Value>) -> Result<(), SchemaError> {
    for key in object.keys() {
        let known = matches!(
            key.as_str(),
            "type"
                | "properties"
                | "required"
                | "patternProperties"
                | "items"
                | "prefixItems"
                | "minItems"
                | "maxItems"
                | "uniqueItems"
                | "minProperties"
                | "maxProperties"
                | "minLength"
                | "maxLength"
                | "pattern"
                | "format"
                | "minimum"
                | "maximum"
                | "exclusiveMinimum"
                | "exclusiveMaximum"
                | "allOf"
                | "anyOf"
                | "oneOf"
                | "enum"
                | "const"
                | "title"
                | "description"
                | "default"
                | "examples"
                | "deprecated"
                | "readOnly"
                | "writeOnly"
                | "$comment"
        );

        if !known {
            return Err(invalid(format!("unsupported keyword `{key}`")));
        }
    }

    Ok(())
}

fn is_integer(value: &Value) -> bool {
    if !value.is_number() {
        return false;
    }

    if value.as_i64().is_some() || value.as_u64().is_some() {
        return true;
    }

    value
        .as_f64()
        .map(|number| number.fract() == 0.0)
        .unwrap_or(false)
}

fn child_pointer(pointer: &str, key: &str) -> String {
    let escaped = key.replace('~', "~0").replace('/', "~1");
    format!("{pointer}/{escaped}")
}

fn error(pointer: &str, message: impl Into<String>) -> ValidationError {
    ValidationError {
        pointer: pointer.to_owned(),
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> SchemaError {
    SchemaError::Invalid(message.into())
}

fn parse_jsonc_object(body: &str) -> Result<Value, SchemaError> {
    let without_comments = strip_comments(body)?;
    let without_trailing_commas = strip_trailing_commas(&without_comments);
    let wrapped = format!("{{\n{without_trailing_commas}\n}}");

    serde_json::from_str(&wrapped).map_err(|error| SchemaError::Parse(error.to_string()))
}

fn strip_comments(input: &str) -> Result<String, SchemaError> {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            output.push(ch);

            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }

            continue;
        }

        if ch == '"' {
            in_string = true;
            output.push(ch);
        } else if ch == '#' {
            while let Some(next) = chars.next() {
                if next == '\n' {
                    output.push('\n');
                    break;
                }
            }
        } else {
            output.push(ch);
        }
    }

    if in_string {
        return Err(SchemaError::Parse("unterminated string".to_owned()));
    }

    Ok(output)
}

fn strip_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut output = String::with_capacity(input.len());
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    while index < chars.len() {
        let ch = chars[index];

        if in_string {
            output.push(ch);

            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }

            index += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            output.push(ch);
            index += 1;
            continue;
        }

        if ch == ',' {
            let mut next = index + 1;

            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }

            if next >= chars.len() || chars[next] == '}' || chars[next] == ']' {
                index += 1;
                continue;
            }
        }

        output.push(ch);
        index += 1;
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(name: &str, body: &str) -> SchemaDef {
        SchemaDef::parse(name, body).expect("schema should parse")
    }

    #[test]
    fn name_must_be_dotted_lowercase() {
        assert!(SchemaDef::parse("plain", r#""type": "string""#).is_err());
        assert!(SchemaDef::parse("Foo.bar", r#""type": "string""#).is_err());
        assert!(SchemaDef::parse("foo.Bar", r#""type": "string""#).is_err());
        assert!(SchemaDef::parse("foo..bar", r#""type": "string""#).is_err());
        assert!(SchemaDef::parse("lang.string", r#""type": "string""#).is_err());
        assert!(SchemaDef::parse("foo.bar", r#""type": "string""#).is_ok());
    }

    #[test]
    fn top_level_value_schema_is_allowed() {
        let schema = parse("foundry.code.path", r#""type": "string", "minLength": 1"#);

        assert!(schema.validate(&json!("a.rs")).is_ok());
        assert!(schema.validate(&json!("")).is_err());
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_are_allowed() {
        let schema = parse(
            "foundry.code.finding",
            r#"
            # a comment
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", },
            },
            "#,
        );

        assert!(schema.validate(&json!({ "path": "a.rs" })).is_ok());
    }

    #[test]
    fn objects_are_closed_by_default() {
        let schema = parse(
            "foundry.code.finding",
            r#"
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string" }
            }
            "#,
        );

        assert!(schema.validate(&json!({ "path": "a.rs" })).is_ok());
        assert!(
            schema
                .validate(&json!({ "path": "a.rs", "extra": 1 }))
                .is_err()
        );
        assert!(schema.validate(&json!({})).is_err());
    }

    #[test]
    fn pattern_properties_allow_matching_keys() {
        let schema = parse(
            "foundry.code.labels",
            r#"
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "patternProperties": {
                "^x-": { "type": "string" }
            }
            "#,
        );

        assert!(
            schema
                .validate(&json!({ "name": "n", "x-owner": "o" }))
                .is_ok()
        );
        assert!(
            schema
                .validate(&json!({ "name": "n", "other": "o" }))
                .is_err()
        );
    }

    #[test]
    fn array_items_and_bounds_are_checked() {
        let schema = parse(
            "foundry.code.paths",
            r#"
            "type": "array",
            "minItems": 1,
            "items": { "type": "string" }
            "#,
        );

        assert!(schema.validate(&json!(["a"])).is_ok());
        assert!(schema.validate(&json!([])).is_err());
        assert!(schema.validate(&json!([1])).is_err());
    }

    #[test]
    fn one_of_requires_exactly_one_match() {
        let schema = parse(
            "foundry.code.choice",
            r#"
            "oneOf": [
                { "type": "string" },
                { "type": "integer" }
            ]
            "#,
        );

        assert!(schema.validate(&json!("a")).is_ok());
        assert!(schema.validate(&json!(1)).is_ok());
        assert!(schema.validate(&json!(true)).is_err());
    }

    #[test]
    fn null_is_not_a_type() {
        assert!(SchemaDef::parse("foo.bar", r#""type": "null""#).is_err());
        assert!(SchemaDef::parse("foo.bar", r#""type": ["string", "null"]"#).is_err());
        assert!(SchemaDef::parse("foo.bar", r#""const": null"#).is_err());
        assert!(SchemaDef::parse("foo.bar", r#""enum": [null]"#).is_err());
    }

    #[test]
    fn unsupported_keywords_are_rejected() {
        assert!(
            SchemaDef::parse(
                "foo.bar",
                r#""type": "object", "additionalProperties": false"#
            )
            .is_err()
        );
        assert!(
            SchemaDef::parse(
                "foo.bar",
                r#""type": "object", "unevaluatedProperties": false"#
            )
            .is_err()
        );
        assert!(SchemaDef::parse("foo.bar", r##""$ref": "#/$defs/foo""##).is_err());
        assert!(SchemaDef::parse("foo.bar", r#""type": "object", "if": {}"#).is_err());
    }

    #[test]
    fn presets_validate() {
        let string = SchemaDef::preset("lang.string").expect("preset");
        assert!(string.validate(&json!("a")).is_ok());
        assert!(string.validate(&json!(1)).is_err());

        let integer = SchemaDef::preset("lang.integer").expect("preset");
        assert!(integer.validate(&json!(1)).is_ok());
        assert!(integer.validate(&json!(1.5)).is_err());
    }
}
