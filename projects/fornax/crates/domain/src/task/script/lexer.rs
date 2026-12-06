//! Source text to tokens.
//!
//! The lexer knows nothing about the grammar: it recognises the reserved words as their own token
//! kinds (so a program can start the statements they introduce) and leaves every other identifier
//! alone for the parser to interpret as a variable, a field name, or a workflow reference.

use super::syntax::ScriptIssue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TokenKind {
    Ident(String),
    Int(i64),
    Str(String),
    True,
    False,
    Null,
    If,
    Else,
    Add,
    To,
    And,
    Or,
    Not,
    Task,
    Event,
    ActiveActors,
    CountChildren,
    CountActiveChildren,
    CountFailedChildren,
    CountAbandonedChildren,
    CreateIssue,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Assign,
    Plus,
    Minus,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Superset,
    Eof,
}

#[derive(Debug, Clone)]
pub(super) struct Token {
    pub(super) kind: TokenKind,
    pub(super) line: usize,
    pub(super) column: usize,
}

pub(super) fn lex(source: &str) -> Result<Vec<Token>, ScriptIssue> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line = 1;
    let mut column = 1;

    let advance = |ch: char, line: &mut usize, column: &mut usize| {
        if ch == '\n' {
            *line += 1;
            *column = 1;
        } else {
            *column += 1;
        }
    };

    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            advance(ch, &mut line, &mut column);
            index += 1;
            continue;
        }
        if ch == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' {
                advance(chars[index], &mut line, &mut column);
                index += 1;
            }
            continue;
        }

        let token_line = line;
        let token_column = column;
        let single = |kind: TokenKind| Token {
            kind,
            line: token_line,
            column: token_column,
        };

        if ch.is_ascii_lowercase() {
            let mut text = String::new();
            while index < chars.len() {
                let current = chars[index];
                if current.is_ascii_lowercase() || current.is_ascii_digit() || current == '_' {
                    text.push(current);
                    advance(current, &mut line, &mut column);
                    index += 1;
                } else {
                    break;
                }
            }
            let kind = match text.as_str() {
                "true" => TokenKind::True,
                "false" => TokenKind::False,
                "null" => TokenKind::Null,
                "if" => TokenKind::If,
                "else" => TokenKind::Else,
                "add" => TokenKind::Add,
                "to" => TokenKind::To,
                "and" => TokenKind::And,
                "or" => TokenKind::Or,
                "not" => TokenKind::Not,
                "task" => TokenKind::Task,
                "event" => TokenKind::Event,
                "active_actors" => TokenKind::ActiveActors,
                "count_children" => TokenKind::CountChildren,
                "count_active_children" => TokenKind::CountActiveChildren,
                "count_failed_children" => TokenKind::CountFailedChildren,
                "count_abandoned_children" => TokenKind::CountAbandonedChildren,
                "create_issue" => TokenKind::CreateIssue,
                _ => TokenKind::Ident(text),
            };
            tokens.push(single(kind));
            continue;
        }

        if ch.is_ascii_digit() {
            let mut text = String::new();
            while index < chars.len() && chars[index].is_ascii_digit() {
                text.push(chars[index]);
                advance(chars[index], &mut line, &mut column);
                index += 1;
            }
            if text.len() > 1 && text.starts_with('0') {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "integer literal must not have leading zeroes",
                ));
            }
            let value = text.parse::<i64>().map_err(|_| {
                ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "integer literal is out of range",
                )
            })?;
            tokens.push(single(TokenKind::Int(value)));
            continue;
        }

        if ch == '\'' {
            advance(ch, &mut line, &mut column);
            index += 1;
            let mut text = String::new();
            let mut closed = false;
            while index < chars.len() {
                let current = chars[index];
                if current == '\'' {
                    advance(current, &mut line, &mut column);
                    index += 1;
                    closed = true;
                    break;
                }
                if current == '\n' {
                    return Err(ScriptIssue::new(
                        "script_syntax_error",
                        token_line,
                        token_column,
                        "string literal must not contain a newline",
                    ));
                }
                if current == '\\' {
                    let Some(&escaped) = chars.get(index + 1) else {
                        break;
                    };
                    let value = match escaped {
                        '\\' => '\\',
                        '\'' => '\'',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => {
                            return Err(ScriptIssue::new(
                                "script_syntax_error",
                                line,
                                column,
                                format!("unknown string escape \\{other}"),
                            ));
                        }
                    };
                    text.push(value);
                    advance(current, &mut line, &mut column);
                    advance(escaped, &mut line, &mut column);
                    index += 2;
                    continue;
                }
                text.push(current);
                advance(current, &mut line, &mut column);
                index += 1;
            }
            if !closed {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "unterminated string literal",
                ));
            }
            tokens.push(single(TokenKind::Str(text)));
            continue;
        }

        let next = chars.get(index + 1).copied();
        let (kind, width) = match ch {
            '(' => (TokenKind::LParen, 1),
            ')' => (TokenKind::RParen, 1),
            '{' => (TokenKind::LBrace, 1),
            '}' => (TokenKind::RBrace, 1),
            ',' => (TokenKind::Comma, 1),
            '.' => (TokenKind::Dot, 1),
            '+' => (TokenKind::Plus, 1),
            '-' => (TokenKind::Minus, 1),
            '⊇' => (TokenKind::Superset, 1),
            '=' if next == Some('=') => (TokenKind::EqEq, 2),
            '=' => (TokenKind::Assign, 1),
            '!' if next == Some('=') => (TokenKind::NotEq, 2),
            '<' if next == Some('=') => (TokenKind::Le, 2),
            '<' => (TokenKind::Lt, 1),
            '>' if next == Some('=') => (TokenKind::Ge, 2),
            '>' => (TokenKind::Gt, 1),
            other => {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    format!("unexpected character {other:?}"),
                ));
            }
        };
        for _ in 0..width {
            advance(chars[index], &mut line, &mut column);
            index += 1;
        }
        tokens.push(single(kind));
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
        column,
    });
    Ok(tokens)
}
