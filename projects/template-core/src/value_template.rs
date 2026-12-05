use crate::TemplateError;
use crate::eval::render_value;
use crate::path::Path;
use crate::scope::Scope;
use data_core::{Object, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringPart {
    Literal(String),
    Expr(Path),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringTemplate {
    parts: Vec<StringPart>,
}

impl StringTemplate {
    pub fn literal(value: impl Into<String>) -> Self {
        Self {
            parts: vec![StringPart::Literal(value.into())],
        }
    }

    pub fn eval(&self, scope: &Scope) -> Result<Value, TemplateError> {
        if self.parts.len() == 1 {
            if let StringPart::Expr(path) = &self.parts[0] {
                return Ok(path
                    .eval(scope)
                    .map_err(|error| TemplateError::Evaluation(error.to_string()))?
                    .clone());
            }
        }

        let mut output = String::new();

        for part in &self.parts {
            match part {
                StringPart::Literal(text) => output.push_str(text),
                StringPart::Expr(path) => {
                    let value = path
                        .eval(scope)
                        .map_err(|error| TemplateError::Evaluation(error.to_string()))?;
                    output.push_str(&render_value(value)?);
                }
            }
        }

        Ok(Value::string(output))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueExpr {
    Literal(Value),
    Path(Path),
    String(StringTemplate),
    Array(Vec<ValueExpr>),
    Object(Vec<(String, ValueExpr)>),
    For {
        var: String,
        iter: Box<ValueExpr>,
        body: Box<ValueExpr>,
    },
}

impl ValueExpr {
    pub fn parse(input: &str) -> Result<Self, TemplateError> {
        let mut parser = Parser::new(input);
        let value = parse_value(&mut parser)?;
        parser.skip_ws_comments();

        if !parser.is_eof() {
            return Err(TemplateError::Parse {
                position: parser.pos(),
                message: "unexpected trailing input".to_owned(),
            });
        }

        Ok(value)
    }

    pub fn eval(&self, scope: &mut Scope) -> Result<Value, TemplateError> {
        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::Path(path) => Ok(path
                .eval(scope)
                .map_err(|error| TemplateError::Evaluation(error.to_string()))?
                .clone()),
            Self::String(template) => template.eval(scope),
            Self::Array(items) => {
                let mut values = Vec::with_capacity(items.len());

                for item in items {
                    values.push(item.eval(scope)?);
                }

                Ok(Value::array(values))
            }
            Self::Object(fields) => {
                let mut object = Object::new();

                for (key, value) in fields {
                    object.set(key, value.eval(scope)?);
                }

                Ok(Value::object(object))
            }
            Self::For { var, iter, body } => {
                let iterable = iter.eval(scope)?;
                let items = iterable.as_array().ok_or_else(|| {
                    TemplateError::Evaluation("for-loop expected an array".to_owned())
                })?;

                let mut values = Vec::with_capacity(items.len());

                for item in items {
                    scope.push_local(var.clone(), item.clone());
                    let result = body.eval(scope);
                    scope.pop_local();
                    values.push(result?);
                }

                Ok(Value::array(values))
            }
        }
    }
}

fn parse_value(parser: &mut Parser<'_>) -> Result<ValueExpr, TemplateError> {
    parser.skip_ws_comments();

    let Some(ch) = parser.peek() else {
        return Err(TemplateError::Parse {
            position: parser.pos(),
            message: "expected value, found end of input".to_owned(),
        });
    };

    match ch {
        '{' => parse_object(parser),
        '[' => parse_array(parser),
        '"' => parse_string_template(parser),
        '-' | '0'..='9' => parser
            .parse_number_value()
            .map(ValueExpr::Literal)
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            }),
        _ if ch.is_ascii_alphabetic() || ch == '_' => {
            if parser.peek_word("true") {
                parser.skip_ws_comments();
                parser
                    .parse_ident()
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })?;
                Ok(ValueExpr::Literal(Value::bool(true)))
            } else if parser.peek_word("false") {
                parser.skip_ws_comments();
                parser
                    .parse_ident()
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })?;
                Ok(ValueExpr::Literal(Value::bool(false)))
            } else {
                parser
                    .parse_path()
                    .map(ValueExpr::Path)
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })
            }
        }
        other => Err(TemplateError::Parse {
            position: parser.pos(),
            message: format!("unexpected character `{other}`"),
        }),
    }
}

fn parse_object(parser: &mut Parser<'_>) -> Result<ValueExpr, TemplateError> {
    parser
        .expect_char('{')
        .map_err(|message| TemplateError::Parse {
            position: parser.pos(),
            message,
        })?;
    parser.skip_ws_comments();

    let mut fields = Vec::new();

    if parser.consume_char('}') {
        return Ok(ValueExpr::Object(fields));
    }

    loop {
        let key = parse_key(parser)?;
        parser
            .expect_char(':')
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;
        let value = parse_value(parser)?;
        fields.push((key, value));

        parser.skip_ws_comments();

        if parser.consume_char('}') {
            break;
        }

        if parser.consume_char(',') {
            parser.skip_ws_comments();
            if parser.consume_char('}') {
                break;
            }
            continue;
        }

        if parser.is_eof() {
            return Err(TemplateError::Parse {
                position: parser.pos(),
                message: "unterminated object".to_owned(),
            });
        }
    }

    Ok(ValueExpr::Object(fields))
}

fn parse_key(parser: &mut Parser<'_>) -> Result<String, TemplateError> {
    parser.skip_ws_comments();

    if parser.peek() == Some('"') {
        parser
            .parse_string_literal()
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })
    } else {
        parser
            .parse_ident()
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })
    }
}

fn parse_array(parser: &mut Parser<'_>) -> Result<ValueExpr, TemplateError> {
    parser
        .expect_char('[')
        .map_err(|message| TemplateError::Parse {
            position: parser.pos(),
            message,
        })?;
    parser.skip_ws_comments();

    if parser.consume_char(']') {
        return Ok(ValueExpr::Array(Vec::new()));
    }

    let first = parse_value(parser)?;

    if parser.peek_word("for") {
        parser.skip_ws_comments();
        parser
            .parse_ident()
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;
        let var = parser
            .parse_ident()
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;

        if !parser.peek_word("in") {
            return Err(TemplateError::Parse {
                position: parser.pos(),
                message: "expected `in` in list comprehension".to_owned(),
            });
        }

        parser
            .parse_ident()
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;

        let iter = parse_value(parser)?;
        parser
            .expect_char(']')
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;

        return Ok(ValueExpr::For {
            var,
            iter: Box::new(iter),
            body: Box::new(first),
        });
    }

    let mut items = vec![first];

    loop {
        parser.skip_ws_comments();

        if parser.consume_char(']') {
            break;
        }

        parser
            .expect_char(',')
            .map_err(|message| TemplateError::Parse {
                position: parser.pos(),
                message,
            })?;
        parser.skip_ws_comments();

        if parser.consume_char(']') {
            break;
        }

        items.push(parse_value(parser)?);
    }

    Ok(ValueExpr::Array(items))
}

fn parse_string_template(parser: &mut Parser<'_>) -> Result<ValueExpr, TemplateError> {
    parser
        .expect_char('"')
        .map_err(|message| TemplateError::Parse {
            position: parser.pos(),
            message,
        })?;

    let mut parts = Vec::new();
    let mut literal = String::new();

    loop {
        let Some(ch) = parser.bump() else {
            return Err(TemplateError::Parse {
                position: parser.pos(),
                message: "unterminated string".to_owned(),
            });
        };

        match ch {
            '"' => {
                if !literal.is_empty() {
                    parts.push(StringPart::Literal(literal));
                }
                break;
            }
            '\\' => {
                let Some(escaped) = parser.bump() else {
                    return Err(TemplateError::Parse {
                        position: parser.pos(),
                        message: "unterminated string escape".to_owned(),
                    });
                };

                match escaped {
                    '"' => literal.push('"'),
                    '\\' => literal.push('\\'),
                    'n' => literal.push('\n'),
                    'r' => literal.push('\r'),
                    't' => literal.push('\t'),
                    other => {
                        return Err(TemplateError::Parse {
                            position: parser.pos(),
                            message: format!("unsupported string escape `\\{other}`"),
                        });
                    }
                }
            }
            '{' if parser.peek() == Some('{') => {
                parser.bump();

                if !literal.is_empty() {
                    parts.push(StringPart::Literal(std::mem::take(&mut literal)));
                }

                let path = parser
                    .parse_path()
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })?;

                parser
                    .expect_char('}')
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })?;
                parser
                    .expect_char('}')
                    .map_err(|message| TemplateError::Parse {
                        position: parser.pos(),
                        message,
                    })?;

                parts.push(StringPart::Expr(path));
            }
            other => literal.push(other),
        }
    }

    Ok(ValueExpr::String(StringTemplate { parts }))
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn pos(&self) -> usize {
        self.pos
    }

    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws_comments(&mut self) {
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }

            if self.peek() == Some('#') {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }

            break;
        }
    }

    fn peek_word(&self, word: &str) -> bool {
        let mut probe = self.clone();
        probe.skip_ws_comments();
        let rest = &probe.input[probe.pos..];

        if !rest.starts_with(word) {
            return false;
        }

        rest[word.len()..]
            .chars()
            .next()
            .map(|ch| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(true)
    }

    fn expect_char(&mut self, expected: char) -> Result<(), String> {
        self.skip_ws_comments();

        match self.peek() {
            Some(ch) if ch == expected => {
                self.bump();
                Ok(())
            }
            Some(ch) => Err(format!(
                "expected `{expected}` at byte {}, found `{ch}`",
                self.pos
            )),
            None => Err(format!(
                "expected `{expected}` at byte {}, found end of input",
                self.pos
            )),
        }
    }

    fn consume_char(&mut self, expected: char) -> bool {
        self.skip_ws_comments();

        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        self.skip_ws_comments();

        let start = self.pos;
        let Some(first) = self.peek() else {
            return Err(format!("expected identifier at byte {}", self.pos));
        };

        if !(first.is_ascii_alphabetic() || first == '_') {
            return Err(format!(
                "expected identifier at byte {}, found `{first}`",
                self.pos
            ));
        }

        self.bump();

        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }

        Ok(self.input[start..self.pos].to_owned())
    }

    fn parse_path(&mut self) -> Result<Path, String> {
        let root = self.parse_ident()?;
        let mut path = Path::new(root);

        loop {
            self.skip_ws_comments();

            match self.peek() {
                Some('.') => {
                    self.bump();
                    let key = self.parse_ident()?;
                    path.push_key(key);
                }
                Some('[') => {
                    self.bump();
                    self.skip_ws_comments();

                    if self.peek() == Some('"') {
                        let key = self.parse_string_literal()?;
                        self.expect_char(']')?;
                        path.push_key(key);
                    } else {
                        let index = self.parse_usize()?;
                        self.expect_char(']')?;
                        path.push_index(index);
                    }
                }
                _ => break,
            }
        }

        Ok(path)
    }

    fn parse_usize(&mut self) -> Result<usize, String> {
        self.skip_ws_comments();

        let start = self.pos;

        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }

        if start == self.pos {
            return Err(format!("expected integer index at byte {}", self.pos));
        }

        self.input[start..self.pos]
            .parse::<usize>()
            .map_err(|error| format!("invalid integer index: {error}"))
    }

    fn parse_number_value(&mut self) -> Result<Value, String> {
        self.skip_ws_comments();

        let start = self.pos;

        if self.peek() == Some('-') {
            self.bump();
        }

        let mut has_digit = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                has_digit = true;
                self.bump();
            } else {
                break;
            }
        }

        if !has_digit {
            return Err(format!("expected number at byte {}", start));
        }

        let mut is_float = false;

        if self.peek() == Some('.') {
            is_float = true;
            self.bump();

            let mut frac_digit = false;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    frac_digit = true;
                    self.bump();
                } else {
                    break;
                }
            }

            if !frac_digit {
                return Err(format!(
                    "expected digits after decimal point at byte {}",
                    self.pos
                ));
            }
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();

            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }

            let mut exp_digit = false;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    exp_digit = true;
                    self.bump();
                } else {
                    break;
                }
            }

            if !exp_digit {
                return Err(format!("expected exponent digits at byte {}", self.pos));
            }
        }

        let text = &self.input[start..self.pos];

        if is_float {
            let number = text
                .parse::<f64>()
                .map_err(|error| format!("invalid number `{text}`: {error}"))?;
            Ok(Value::number(number))
        } else if let Ok(value) = text.parse::<i64>() {
            Ok(Value::integer(value))
        } else {
            let number = text
                .parse::<f64>()
                .map_err(|error| format!("invalid number `{text}`: {error}"))?;
            Ok(Value::number(number))
        }
    }

    fn parse_string_literal(&mut self) -> Result<String, String> {
        self.skip_ws_comments();

        if self.peek() != Some('"') {
            return Err(format!("expected string at byte {}", self.pos));
        }

        self.bump();
        let mut output = String::new();

        loop {
            let Some(ch) = self.bump() else {
                return Err("unterminated string".to_owned());
            };

            match ch {
                '"' => return Ok(output),
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err("unterminated string escape".to_owned());
                    };

                    match escaped {
                        '"' => output.push('"'),
                        '\\' => output.push('\\'),
                        'n' => output.push('\n'),
                        'r' => output.push('\r'),
                        't' => output.push('\t'),
                        other => {
                            return Err(format!("unsupported string escape `\\{other}`"));
                        }
                    }
                }
                other => output.push(other),
            }
        }
    }
}

impl Clone for Parser<'_> {
    fn clone(&self) -> Self {
        Self {
            input: self.input,
            pos: self.pos,
        }
    }
}
