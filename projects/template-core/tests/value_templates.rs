use data_core::{Object, Value};
use serde_json::json;
use template_core::{Condition, Scope, ValueExpr};

fn object(fields: &[(&str, Value)]) -> Value {
    let mut object = Object::new();
    for (key, value) in fields {
        object.set(key, value.clone());
    }
    Value::object(object)
}

#[test]
fn value_template_supports_list_comprehensions() {
    let template = ValueExpr::parse(
        r#"
        {
          task_id: input.task_id
          findings: [
            { path: f.path, line: f.line }
            for f in llm.findings
          ]
        }
        "#,
    )
    .expect("parse template");

    let mut scope = Scope::new();
    scope.set_root("input", object(&[("task_id", Value::string("t1"))]));
    scope.set_root(
        "llm",
        object(&[(
            "findings",
            Value::array(vec![
                object(&[("path", Value::string("a.rs")), ("line", Value::integer(3))]),
                object(&[("path", Value::string("b.rs")), ("line", Value::integer(7))]),
            ]),
        )]),
    );

    let value = template.eval(&mut scope).expect("evaluate template");

    assert_eq!(
        value.to_json().unwrap(),
        json!({
            "task_id": "t1",
            "findings": [
                { "path": "a.rs", "line": 3 },
                { "path": "b.rs", "line": 7 }
            ]
        })
    );
}

#[test]
fn whole_string_interpolation_preserves_type() {
    let template = ValueExpr::parse(r#""{{llm.findings}}""#).expect("parse template");

    let mut scope = Scope::new();
    scope.set_root(
        "llm",
        object(&[(
            "findings",
            Value::array(vec![Value::integer(1), Value::integer(2)]),
        )]),
    );

    let value = template.eval(&mut scope).expect("evaluate template");

    assert_eq!(value.to_json().unwrap(), json!([1, 2]));
}

#[test]
fn text_template_supports_for_loops() {
    let template = template_core::Template::parse(
        r#"Files:
{{for f in files}}
- {{f.path}}
{{end}}"#,
    )
    .expect("parse text template");

    let root = object(&[(
        "files",
        Value::array(vec![
            object(&[("path", Value::string("a.rs"))]),
            object(&[("path", Value::string("b.rs"))]),
        ]),
    )]);

    let text = template.render(&root).expect("render");

    assert_eq!(text, "Files:\n\n- a.rs\n\n- b.rs\n");
}

#[test]
fn condition_supports_comparisons_and_boolean_operators() {
    let condition = Condition::parse("output.count > 3 and output.ready").expect("parse condition");

    let mut scope = Scope::new();
    scope.set_root(
        "output",
        object(&[("count", Value::integer(4)), ("ready", Value::bool(true))]),
    );

    assert!(condition.eval(&scope).expect("evaluate"));

    scope.set_root(
        "output",
        object(&[("count", Value::integer(2)), ("ready", Value::bool(true))]),
    );

    assert!(!condition.eval(&scope).expect("evaluate"));
}

#[test]
fn condition_rejects_arithmetic() {
    assert!(Condition::parse("output.count + 1 > 3").is_err());
}

#[test]
fn condition_supports_not_and_parentheses() {
    let condition = Condition::parse(r#"not (output.status == "clean" or output.retryable)"#)
        .expect("parse condition");

    let mut scope = Scope::new();
    scope.set_root(
        "output",
        object(&[
            ("status", Value::string("clean")),
            ("retryable", Value::bool(false)),
        ]),
    );

    assert!(!condition.eval(&scope).expect("evaluate"));
}
