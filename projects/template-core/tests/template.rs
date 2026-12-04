use data_core::{Object, Value};
use template_core::{Template, TemplateError};

fn fixture() -> Value {
    let mut root = Object::new();

    root.set("task", Value::string("login"));
    root.set("count", Value::integer(3));

    let mut project = Object::new();
    project.set("name", Value::string("foundry"));
    root.set("project", Value::object(project));

    root.set(
        "items",
        Value::array(vec![Value::integer(1), Value::integer(2)]),
    );

    root.set("empty", Value::null());

    Value::object(root)
}

#[test]
fn renders_flat_variables() {
    let root = fixture();
    let template = Template::parse("任务：{{task}}，次数：{{count}}").unwrap();

    assert_eq!(template.render(&root).unwrap(), "任务：login，次数：3");
}

#[test]
fn renders_nested_values_and_json_arrays() {
    let root = fixture();
    let template = Template::parse("{{project.name}}|{{items}}").unwrap();

    assert_eq!(template.render(&root).unwrap(), "foundry|[1,2]");
}

#[test]
fn renders_indices_and_literals() {
    let root = fixture();
    let template =
        Template::parse(r#"{{items.0}}|{{items[1]}}|{{"ok"}}|{{3.5}}|{{true}}|{{null}}"#).unwrap();

    assert_eq!(template.render(&root).unwrap(), "1|2|ok|3.5|true|");
}

#[test]
fn evaluates_arithmetic() {
    let root = fixture();
    let template =
        Template::parse("{{1 + 2 * 3}}|{{(1 + 2) * 3}}|{{10 / 4}}|{{10 % 4}}|{{-3 + 1}}").unwrap();

    assert_eq!(template.render(&root).unwrap(), "7|9|2.5|2|-2");
}

#[test]
fn evaluates_comparisons_and_logic() {
    let root = fixture();
    let template = Template::parse(
        r#"{{1 < 2}}|{{2 == 2}}|{{2 != 3}}|{{"a" < "b"}}|{{true && false}}|{{true || missing}}|{{!false}}"#,
    )
    .unwrap();

    assert_eq!(
        template.render(&root).unwrap(),
        "true|true|true|true|false|true|true"
    );
}

#[test]
fn evaluates_ternary_and_string_concat() {
    let root = fixture();
    let template = Template::parse(r#"{{true ? "yes" : "no"}}|{{"a" + 1}}"#).unwrap();

    assert_eq!(template.render(&root).unwrap(), "yes|a1");
}

#[test]
fn short_circuits_logical_operators() {
    let root = fixture();

    assert_eq!(
        Template::parse("{{false && missing}}")
            .unwrap()
            .render(&root)
            .unwrap(),
        "false"
    );
    assert_eq!(
        Template::parse("{{true || missing}}")
            .unwrap()
            .render(&root)
            .unwrap(),
        "true"
    );
}

#[test]
fn fails_on_type_error() {
    let root = fixture();
    let template = Template::parse("{{1 + true}}").unwrap();
    let error = template.render(&root).unwrap_err();

    assert!(matches!(error, TemplateError::Type(_)));
}

#[test]
fn fails_on_missing_field() {
    let root = fixture();
    let template = Template::parse("{{project.missing}}").unwrap();
    let error = template.render(&root).unwrap_err();

    assert!(matches!(error, TemplateError::MissingField(_)));
}

#[test]
fn fails_on_index_out_of_bounds() {
    let root = fixture();
    let template = Template::parse("{{items.9}}").unwrap();
    let error = template.render(&root).unwrap_err();

    assert!(matches!(error, TemplateError::IndexOutOfBounds(9)));
}

#[test]
fn renders_null_as_empty() {
    let root = fixture();
    let template = Template::parse("x{{empty}}y").unwrap();

    assert_eq!(template.render(&root).unwrap(), "xy");
}

#[test]
fn fails_on_missing_variable() {
    let root = fixture();
    let template = Template::parse("{{missing}}").unwrap();
    let error = template.render(&root).unwrap_err();

    assert!(matches!(error, TemplateError::MissingVariable(_)));
}

#[test]
fn fails_on_unclosed_variable() {
    let error = Template::parse("{{task").unwrap_err();
    assert!(matches!(error, TemplateError::UnclosedVariable(_)));
}

#[test]
fn fails_on_empty_variable() {
    let error = Template::parse("{{  }}").unwrap_err();
    assert!(matches!(error, TemplateError::EmptyVariable));
}

#[test]
fn fails_on_invalid_expression() {
    let error = Template::parse("{{a..b}}").unwrap_err();
    assert!(matches!(error, TemplateError::Parse { .. }));
}

#[test]
fn a_parse_error_names_a_byte_offset_in_the_template() {
    // The offset has to index the template the caller holds, not the trimmed expression
    // fragment: with a prefix (and multi-byte text in it) the old character index pointed at
    // a different place.
    let error = Template::parse("前缀 {{ a..b }}").unwrap_err();
    let TemplateError::Parse { position, .. } = error else {
        panic!("expected a parse error, got {error:?}");
    };
    // `前缀 ` is 7 bytes, `{{ ` two more, then `a` - the second `.` of `..` is at byte 12.
    assert_eq!(
        position, 12,
        "position {position} does not name the rejected dot"
    );
    assert_eq!(&"前缀 {{ a..b }}"[position..position + 1], ".");

    let error = Template::parse("{{ \"中文\".x!1 }}").unwrap_err();
    let TemplateError::Parse { position, .. } = error else {
        panic!("expected a parse error, got {error:?}");
    };
    assert_eq!(
        &"{{ \"中文\".x!1 }}"[position..position + 1],
        "!",
        "position {position} is not the rejected character"
    );
}

#[test]
fn field_access_on_a_non_object_is_a_type_error() {
    let error = Template::parse("{{ task.foo }}")
        .unwrap()
        .render(&fixture())
        .unwrap_err();
    assert!(
        matches!(error, TemplateError::Type(_)),
        "expected a type error, got {error:?}"
    );
}

#[test]
fn indexing_a_non_array_is_a_type_error() {
    let error = Template::parse("{{ project[0] }}")
        .unwrap()
        .render(&fixture())
        .unwrap_err();
    assert!(
        matches!(error, TemplateError::Type(_)),
        "expected a type error, got {error:?}"
    );
}

#[test]
fn large_integers_are_arithmetic_numbers() {
    let mut root = Object::new();
    root.set("ts", Value::integer(1_700_000_000_000_000_123));
    root.set("big", Value::integer(9_007_199_254_740_993));
    let set = Value::object(root);

    // Large integers divide exactly like small ones.
    assert_eq!(
        Template::parse("{{ big + 2 }}")
            .unwrap()
            .render(&set)
            .unwrap(),
        "9007199254740995"
    );
    assert_eq!(
        Template::parse("{{ ts % 10 }}")
            .unwrap()
            .render(&set)
            .unwrap(),
        "3"
    );

    // Division that is neither exact nor representable as `f64` reports a
    // precision problem instead of claiming the value is not a number.
    for expression in ["{{ big / 7 }}", "{{ ts / 1000 }}"] {
        let error = Template::parse(expression)
            .unwrap()
            .render(&set)
            .unwrap_err();
        assert!(
            matches!(error, TemplateError::Precision(_)),
            "expected a precision error for {expression}, got {error:?}"
        );
    }
}

#[test]
fn deeply_nested_expressions_are_rejected_instead_of_overflowing() {
    let long_chain = format!("{{{{ {} }}}}", vec!["1"; 1000].join(" + "));
    let error = Template::parse(&long_chain).unwrap_err();
    assert!(
        matches!(error, TemplateError::Parse { .. }),
        "expected a parse error, got {error:?}"
    );

    let deep_unary = format!("{{{{ {}1 }}}}", "!".repeat(1000));
    assert!(matches!(
        Template::parse(&deep_unary).unwrap_err(),
        TemplateError::Parse { .. }
    ));

    let deep_parens = format!("{{{{ {}1{} }}}}", "(".repeat(1000), ")".repeat(1000));
    assert!(matches!(
        Template::parse(&deep_parens).unwrap_err(),
        TemplateError::Parse { .. }
    ));
}

#[test]
fn integer_literals_are_not_rounded_through_f64() {
    let set = Value::object(Object::new());

    // Above 2^53 an `f64` cannot hold every integer: a literal that was parsed
    // as one would silently become a different number.
    assert_eq!(
        Template::parse("{{ 9007199254740993 }}")
            .unwrap()
            .render(&set)
            .unwrap(),
        "9007199254740993"
    );
    assert_eq!(
        Template::parse("{{ 1700000000000000123 + 1 }}")
            .unwrap()
            .render(&set)
            .unwrap(),
        "1700000000000000124"
    );

    // A literal that does not fit in `i64` is reported, not rounded.
    let error = Template::parse("{{ 99999999999999999999 }}").unwrap_err();
    assert!(
        matches!(error, TemplateError::Parse { .. }),
        "expected a parse error, got {error:?}"
    );

    // Fractional and exponent literal stay floating point.
    assert_eq!(
        Template::parse("{{ 1.5 }}").unwrap().render(&set).unwrap(),
        "1.5"
    );
}

#[test]
fn division_by_zero_is_reported_the_same_way_for_floats() {
    let set = Value::object(Object::new());

    for expression in ["{{ 1 / 0 }}", "{{ 0.5 / 0 }}", "{{ 1.5 % 0 }}"] {
        let error = Template::parse(expression)
            .unwrap()
            .render(&set)
            .unwrap_err();
        assert!(
            matches!(error, TemplateError::Type(_)),
            "expected a type error for {expression}, got {error:?}"
        );
    }
}
