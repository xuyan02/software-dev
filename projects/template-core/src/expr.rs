//! The expression syntax a `{{ }}` holds, and the parser that builds it.
//!
//! Expressions are parsed once, when the template is parsed, into the tree [`eval`]
//! walks ([`crate::eval`]). Two bounds live here: parenthesis/unary nesting is counted
//! while parsing, and the finished tree is measured again ([`expr_depth`]) because
//! chained binary operators build a left-deep tree iteratively and so never recurse
//! while parsing. Both refusals are [`TemplateError::TooDeep`], so a template that
//! cannot be evaluated safely is never accepted by [`Template::parse`].

use data_core::Value;

use crate::MAX_DEPTH;
use crate::TemplateError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expr {
    Literal(Value),
    Variable(String),
    Field {
        base: Box<Expr>,
        name: String,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Ternary {
        condition: Box<Expr>,
        then_branch: Box<Expr>,
        else_branch: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Not,
    Neg,
    Pos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

/// Maximum expression nesting. Parsing enforces it while building the AST and
/// evaluation enforces it again so a hand-built or deeply chained expression can
/// never recurse until the process stack overflows (a stack overflow aborts the
/// process, it is not catchable as `TemplateError`).
fn expr_depth(root: &Expr) -> usize {
    let mut stack = vec![(root, 1usize)];
    let mut deepest = 0;

    while let Some((expr, depth)) = stack.pop() {
        deepest = deepest.max(depth);
        match expr {
            Expr::Literal(_) | Expr::Variable(_) => {}
            Expr::Field { base, .. } => stack.push((base, depth + 1)),
            Expr::Index { base, index } => {
                stack.push((base, depth + 1));
                stack.push((index, depth + 1));
            }
            Expr::Unary { expr, .. } => stack.push((expr, depth + 1)),
            Expr::Binary { left, right, .. } => {
                stack.push((left, depth + 1));
                stack.push((right, depth + 1));
            }
            Expr::Ternary {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push((condition, depth + 1));
                stack.push((then_branch, depth + 1));
                stack.push((else_branch, depth + 1));
            }
        }
    }

    deepest
}

pub(crate) struct ExprParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
    /// Byte offset of the parsed expression inside the template it came from. Errors are
    /// reported against the template, not against the expression fragment: `pos` is a
    /// character index into `chars`, which is neither the template's byte offset nor its
    /// character offset, so "parse error at character N" used to point at the wrong place as
    /// soon as the template had a prefix or the expression contained multi-byte characters.
    offset: usize,
}

impl ExprParser {
    pub(crate) fn new_at(input: &str, offset: usize) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
            depth: 0,
            offset,
        }
    }

    /// Byte offset inside the template of the character the parser stopped at.
    fn template_position(&self) -> usize {
        self.offset
            + self.chars[..self.pos]
                .iter()
                .map(|c| c.len_utf8())
                .sum::<usize>()
    }

    pub(crate) fn parse(mut self) -> Result<Expr, TemplateError> {
        let expr = self.parse_ternary()?;
        self.skip_whitespace();
        if self.peek().is_some() {
            return Err(self.error("unexpected trailing input"));
        }
        // Parenthesis/unary recursion is bounded while parsing; chained binary
        // operators build a left-deep tree iteratively, so the finished AST is
        // measured too. A too-deep tree would overflow the stack in `eval`.
        if expr_depth(&expr) > MAX_DEPTH {
            return Err(self.error("expression nesting is too deep"));
        }
        Ok(expr)
    }

    fn enter(&mut self) -> Result<(), TemplateError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error("expression nesting is too deep"));
        }
        Ok(())
    }

    fn parse_ternary(&mut self) -> Result<Expr, TemplateError> {
        self.enter()?;
        let result = self.parse_ternary_inner();
        self.depth -= 1;
        result
    }

    fn parse_ternary_inner(&mut self) -> Result<Expr, TemplateError> {
        let condition = self.parse_or()?;
        self.skip_whitespace();
        if !self.eat('?') {
            return Ok(condition);
        }

        let then_branch = self.parse_ternary()?;
        self.skip_whitespace();
        self.expect(':')?;
        let else_branch = self.parse_ternary()?;

        Ok(Expr::Ternary {
            condition: Box::new(condition),
            then_branch: Box::new(then_branch),
            else_branch: Box::new(else_branch),
        })
    }

    fn parse_or(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_and()?;
        loop {
            self.skip_whitespace();

            let right = if self.eat_str("||") || self.eat_word("or") {
                self.parse_and()?
            } else {
                return Ok(expr);
            };

            expr = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_and(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_equality()?;
        loop {
            self.skip_whitespace();

            let right = if self.eat_str("&&") || self.eat_word("and") {
                self.parse_equality()?
            } else {
                return Ok(expr);
            };

            expr = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_equality(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_comparison()?;
        loop {
            self.skip_whitespace();
            let op = if self.eat_str("==") {
                BinaryOp::Eq
            } else if self.eat_str("!=") {
                BinaryOp::Ne
            } else {
                return Ok(expr);
            };

            let right = self.parse_comparison()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_comparison(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_additive()?;
        loop {
            self.skip_whitespace();
            let op = if self.eat_str("<=") {
                BinaryOp::Le
            } else if self.eat_str(">=") {
                BinaryOp::Ge
            } else if self.eat('<') {
                BinaryOp::Lt
            } else if self.eat('>') {
                BinaryOp::Gt
            } else {
                return Ok(expr);
            };

            let right = self.parse_additive()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_additive(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_multiplicative()?;
        loop {
            self.skip_whitespace();
            let op = if self.eat('+') {
                BinaryOp::Add
            } else if self.eat('-') {
                BinaryOp::Sub
            } else {
                return Ok(expr);
            };

            let right = self.parse_multiplicative()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_unary()?;
        loop {
            self.skip_whitespace();
            let op = if self.eat('*') {
                BinaryOp::Mul
            } else if self.eat('/') {
                BinaryOp::Div
            } else if self.eat('%') {
                BinaryOp::Rem
            } else {
                return Ok(expr);
            };

            let right = self.parse_unary()?;
            expr = Expr::Binary {
                op,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
    }

    fn parse_unary(&mut self) -> Result<Expr, TemplateError> {
        self.enter()?;
        let result = self.parse_unary_inner();
        self.depth -= 1;
        result
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, TemplateError> {
        self.skip_whitespace();

        if self.eat('!') || self.eat_word("not") {
            return Ok(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat('-') {
            return Ok(Expr::Unary {
                op: UnaryOp::Neg,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat('+') {
            return Ok(Expr::Unary {
                op: UnaryOp::Pos,
                expr: Box::new(self.parse_unary()?),
            });
        }

        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, TemplateError> {
        let mut expr = self.parse_primary()?;

        loop {
            self.skip_whitespace();
            if self.eat('.') {
                self.skip_whitespace();
                if self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    let index = self.parse_usize()?;
                    let index =
                        i64::try_from(index).map_err(|_| self.error("array index is too large"))?;
                    expr = Expr::Index {
                        base: Box::new(expr),
                        index: Box::new(Expr::Literal(Value::integer(index))),
                    };
                } else {
                    let name = self.parse_identifier()?;
                    expr = Expr::Field {
                        base: Box::new(expr),
                        name,
                    };
                }
            } else if self.eat('[') {
                let index = self.parse_ternary()?;
                self.skip_whitespace();
                self.expect(']')?;
                expr = Expr::Index {
                    base: Box::new(expr),
                    index: Box::new(index),
                };
            } else {
                return Ok(expr);
            }
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, TemplateError> {
        self.skip_whitespace();
        match self.peek() {
            Some('"') | Some('\'') => Ok(Expr::Literal(self.parse_string()?)),
            Some(ch) if ch.is_ascii_digit() => Ok(Expr::Literal(self.parse_number()?)),
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                let name = self.parse_identifier()?;
                match name.as_str() {
                    "true" => Ok(Expr::Literal(Value::bool(true))),
                    "false" => Ok(Expr::Literal(Value::bool(false))),
                    "null" => Ok(Expr::Literal(Value::null())),
                    _ => Ok(Expr::Variable(name)),
                }
            }
            Some('(') => {
                self.pos += 1;
                let expr = self.parse_ternary()?;
                self.skip_whitespace();
                self.expect(')')?;
                Ok(expr)
            }
            _ => Err(self.error("expected expression")),
        }
    }

    fn parse_identifier(&mut self) -> Result<String, TemplateError> {
        let start = self.pos;
        match self.peek() {
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                self.pos += 1;
            }
            _ => return Err(self.error("expected identifier")),
        }

        while self
            .peek()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            self.pos += 1;
        }

        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn parse_usize(&mut self) -> Result<usize, TemplateError> {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.pos += 1;
        }

        if start == self.pos {
            return Err(self.error("expected array index"));
        }

        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse()
            .map_err(|_| self.error("array index is too large"))
    }

    fn parse_number(&mut self) -> Result<Value, TemplateError> {
        let start = self.pos;

        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.pos += 1;
        }

        if self.peek() == Some('.') {
            self.pos += 1;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let exponent_start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.pos += 1;
            }
            if exponent_start == self.pos {
                return Err(self.error("expected exponent digits"));
            }
        }

        let text: String = self.chars[start..self.pos].iter().collect();
        // An integer literal stays an integer: going through `f64` would round
        // anything above 2^53 (ids, timestamps) to a different number, silently
        // and before any arithmetic could notice.
        let integral = !text.contains(['.', 'e', 'E']);
        if integral {
            return match text.parse::<i64>() {
                Ok(value) => Ok(Value::integer(value)),
                Err(_) => Err(self.error("integer literal is too large")),
            };
        }
        let value = text
            .parse::<f64>()
            .map_err(|_| self.error("invalid number"))?;
        Ok(Value::number(value))
    }

    fn parse_string(&mut self) -> Result<Value, TemplateError> {
        let quote = self.bump().expect("quote");
        let mut output = String::new();

        loop {
            match self.bump() {
                Some(ch) if ch == quote => return Ok(Value::string(output)),
                Some('\\') => match self.bump() {
                    Some('\\') => output.push('\\'),
                    Some('\'') => output.push('\''),
                    Some('"') => output.push('"'),
                    Some('n') => output.push('\n'),
                    Some('r') => output.push('\r'),
                    Some('t') => output.push('\t'),
                    _ => return Err(self.error("invalid string escape")),
                },
                Some(ch) => output.push(ch),
                None => return Err(self.error("unclosed string literal")),
            }
        }
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_str(&mut self, expected: &str) -> bool {
        let mut pos = self.pos;
        for ch in expected.chars() {
            if self.chars.get(pos) != Some(&ch) {
                return false;
            }
            pos += 1;
        }
        self.pos = pos;
        true
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let start = self.pos;

        for (offset, ch) in word.chars().enumerate() {
            if self.chars.get(start + offset) != Some(&ch) {
                return false;
            }
        }

        let end = start + word.len();

        if self
            .chars
            .get(end)
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        {
            return false;
        }

        self.pos = end;
        true
    }

    fn expect(&mut self, expected: char) -> Result<(), TemplateError> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(self.error(&format!("expected '{expected}'")))
        }
    }

    fn error(&self, message: &str) -> TemplateError {
        TemplateError::Parse {
            position: self.template_position(),
            message: message.to_owned(),
        }
    }
}
