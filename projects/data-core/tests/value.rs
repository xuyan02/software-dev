use data_core::{Object, Path, PathSegment, Value, ValueType};
use serde_json::json;

fn object_with_status() -> Value {
    let mut object = Object::new();
    object.set("status", Value::string("failed"));
    object.set("count", Value::integer(3));
    Value::object(object)
}

#[test]
fn small_integers_are_inline_values() {
    let value = Value::integer(42);

    assert_eq!(value.as_i64(), Some(42));
    assert_eq!(value.type_of(), ValueType::Number);
}

#[test]
fn value_is_eight_bytes() {
    assert_eq!(std::mem::size_of::<Value>(), 8);
}

#[test]
fn large_integers_remain_i64() {
    let value = Value::integer(i64::MAX);

    assert_eq!(value.as_i64(), Some(i64::MAX));
    assert_eq!(value.as_f64(), None);
    assert_eq!(value.as_f32(), None);
}

#[test]
fn accessors_are_value_based() {
    let one = Value::number(1.0);
    assert_eq!(one.as_i32(), Some(1));
    assert_eq!(one.as_i64(), Some(1));
    assert_eq!(one.as_f32(), Some(1.0));
    assert_eq!(one.as_f64(), Some(1.0));

    let half = Value::number(1.5);
    assert_eq!(half.as_i32(), None);
    assert_eq!(half.as_i64(), None);
    assert_eq!(half.as_f32(), Some(1.5));
    assert_eq!(half.as_f64(), Some(1.5));

    let tenth = Value::number(0.1);
    assert_eq!(tenth.as_f32(), None);
    assert_eq!(tenth.as_f64(), Some(0.1));

    let exact = Value::integer((1i64 << 53) + 1);
    assert_eq!(exact.as_i64(), Some((1i64 << 53) + 1));
    assert_eq!(exact.as_f64(), None);
    assert_eq!(exact.as_f32(), None);

    assert_eq!(
        Value::integer(1i64 << 53).as_f64(),
        Some((1i64 << 53) as f64)
    );

    let nan = Value::number(f64::NAN);
    assert_eq!(nan.as_i32(), None);
    assert_eq!(nan.as_i64(), None);
    assert_eq!(nan.as_f32(), None);
    assert_eq!(nan.as_f64(), None);
}

#[test]
fn reads_nested_object_fields() {
    let name = Value::string("fornax");

    let mut project = Object::new();
    project.set("name", name);
    let project = Value::object(project);

    let mut root = Object::new();
    root.set("project", project);
    let root = Value::object(root);

    let path = Path::parse("project.name").unwrap();
    assert_eq!(root.get(&path).unwrap().as_str(), Some("fornax"));
}

#[test]
fn reads_array_elements() {
    let one = Value::integer(1);
    let two = Value::integer(2);
    let array = Value::array(vec![one, two]);

    let path = Path::parse("1").unwrap();
    assert_eq!(array.get(&path).unwrap().as_i64(), Some(2));
}

#[test]
fn reports_object_types() {
    let value = object_with_status();

    assert!(matches!(value.type_of(), ValueType::Object(_)));
}

#[test]
fn round_trips_json() {
    let input = json!({
        "status": "failed",
        "count": 3,
        "items": [1, 2, 3],
        "project": {"name": "fornax"}
    });

    let value = Value::from_json(&input).unwrap();
    let output = value.to_json().unwrap();

    assert_eq!(output, input);
}

#[test]
fn floats_round_trip_as_floats() {
    // `1.0` and `1` are different JSON numbers. `Value::number` normalizes an integral float to
    // the integer representation, so the JSON boundary keeps the float arm as it is: otherwise
    // `to_json` could never reproduce the input it was given.
    let input = json!({"ratio": 1.0, "half": 0.5});
    let value = Value::from_json(&input).unwrap();
    assert_eq!(value.to_json().unwrap(), input);

    // The representation is not what the number is: an integral float still equals the integer
    // it denotes and still reads through the accessors as that number.
    let one = Value::from_json(&json!(1.0)).unwrap();
    assert_eq!(one, Value::number(1.0));
    assert_eq!(one.as_i64(), Some(1));
    assert_eq!(one.as_f64(), Some(1.0));

    // Equal values keep their own representation, so they write different JSON: what
    // `from_json` built stays `1.0`, and what `Value::number` normalized writes `1`.
    assert_eq!(one.to_json().unwrap(), json!(1.0));
    assert_eq!(Value::number(1.0).to_json().unwrap(), json!(1));
}

#[test]
fn rejects_non_finite_floats_in_json() {
    let value = Value::number(f64::NAN);
    assert!(value.to_json().is_err());
}

#[test]
fn rejects_invalid_paths() {
    assert!(Path::parse("").is_err());
    assert!(Path::parse("a..b").is_err());
    assert!(Path::parse("a.1b").is_err());
}

#[test]
fn clones_keep_heap_values_alive() {
    let value = Value::string("kept");
    let clone = value.clone();

    drop(value);

    assert_eq!(clone.as_str(), Some("kept"));
}

#[test]
fn equal_by_content_not_by_allocation() {
    assert_eq!(Value::string("a"), Value::string("a"));
    assert_eq!(
        Value::array(vec![Value::integer(1)]),
        Value::array(vec![Value::integer(1)])
    );
    assert_ne!(
        Value::array(vec![Value::integer(1)]),
        Value::array(vec![Value::integer(2)])
    );

    let mut left = Object::new();
    left.set("a", Value::integer(1));
    left.set("b", Value::string("x"));
    let mut right = Object::new();
    // Same entries, different insertion order: objects are equal by content.
    right.set("b", Value::string("x"));
    right.set("a", Value::integer(1));
    assert_eq!(Value::object(left.clone()), Value::object(right.clone()));

    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let hash = |value: &Value| {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash(&Value::string("a")), hash(&Value::string("a")));
    assert_eq!(hash(&Value::object(left)), hash(&Value::object(right)));
    assert_eq!(hash(&Value::integer(2)), hash(&Value::number(2.0)));
}

#[test]
fn path_can_address_arbitrary_keys() {
    let mut inner = Object::new();
    inner.set("user-name", Value::string("alice"));
    let mut outer = Object::new();
    outer.set("$ref", Value::string("x"));
    outer.set("0", Value::string("zero"));
    outer.set("inner", Value::object(inner));

    let root = Value::object(outer);

    assert_eq!(
        root.get(&Path::key("$ref"))
            .and_then(|value| value.as_str().map(str::to_owned)),
        Some("x".to_owned())
    );
    assert_eq!(
        root.get(&Path::from_segments([
            PathSegment::Key("inner".into()),
            PathSegment::Key("user-name".into()),
        ]))
        .and_then(|value| value.as_str().map(str::to_owned)),
        Some("alice".to_owned())
    );
    // The numeric key is reachable as a key, while `parse("0")` is an index.
    assert_eq!(
        root.get(&Path::key("0"))
            .and_then(|value| value.as_str().map(str::to_owned)),
        Some("zero".to_owned())
    );
    assert_eq!(
        Path::parse("0").unwrap().segments(),
        &[PathSegment::Index(0)][..]
    );
}

#[test]
fn integers_above_the_i64_range_are_rejected_instead_of_rounded() {
    // `u64::MAX` does not fit in `i64`. Rounding it into an `f64` produced a
    // different number (and a float), so `to_json` could never reproduce the
    // input; the conversion has to fail instead.
    let error = Value::from_json(&json!(u64::MAX)).unwrap_err();
    assert!(matches!(error, data_core::ValueError::IntegerOutOfRange(_)));

    // The largest integer that does fit still round-trips exactly.
    let value = Value::from_json(&json!(i64::MAX)).unwrap();
    assert_eq!(value.as_i64(), Some(i64::MAX));
    assert_eq!(value.to_json().unwrap(), json!(i64::MAX));
}

#[test]
fn an_integer_and_a_float_are_equal_only_when_the_conversion_is_exact() {
    // 2^63 is the first f64 past `i64::MAX`; `i64::MAX as f64` rounds up to it,
    // so comparing through `as f64` reported two different numbers as equal and
    // made `Eq` non-transitive.
    let integer = Value::integer(i64::MAX);
    let float = Value::number(9_223_372_036_854_775_808.0);
    assert_ne!(integer, float);

    // Values that do convert exactly stay equal, and still hash alike.
    let exact = Value::integer(1 << 53);
    let exact_float = Value::number((1u64 << 53) as f64);
    assert_eq!(exact, exact_float);
}

#[test]
fn values_nested_past_the_depth_bound_are_refused_instead_of_overflowing() {
    // The nesting depth of an input is not something this crate controls, and both
    // conversions walk it recursively: a stack overflow there is an abort, not an
    // error a caller can turn into a message.
    let mut deep = json!(0);
    for _ in 0..=data_core::MAX_DEPTH {
        deep = json!([deep]);
    }
    let error = Value::from_json(&deep).unwrap_err();
    assert!(matches!(error, data_core::ValueError::TooDeep(_)));

    // The same bound holds on the way out, so a value built by hand through the
    // public constructors cannot walk deeper either.
    let mut value = Value::integer(0);
    for _ in 0..=data_core::MAX_DEPTH {
        value = Value::array(vec![value]);
    }
    let error = value.to_json().unwrap_err();
    assert!(matches!(error, data_core::ValueError::TooDeep(_)));

    // Just inside the bound still round-trips.
    let mut nested = json!(0);
    for _ in 0..data_core::MAX_DEPTH {
        nested = json!([nested]);
    }
    let value = Value::from_json(&nested).unwrap();
    assert_eq!(value.to_json().unwrap(), nested);
}
