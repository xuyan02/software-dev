//! The textual workflow DSL.
//!
//! This is a front end for [`WorkflowBody`](super::ast::WorkflowBody). It
//! compiles to the same AST the JSON definitions use, so validation, storage
//! and the interpreter keep one representation.

use super::ast::{
    ActionSpec, CreateChild, CreatedEffect, EventKind, EventSpec, InitialValue, LUA_SCHEMA_VERSION,
    OperationSpec, VarSpec, WorkflowBody, WorkflowStage,
};
use crate::RoleKind;
use crate::script::VarType;
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
#[error("line {line}, column {column}: {message}")]
pub struct DslError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// A parsed workflow source and its catalog metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowSource {
    pub id: String,
    /// `workflow_definitions.title`; defaults to the id.
    pub title: String,
    pub body: WorkflowBody,
}

/// Parse one `.workflow` source.
pub fn parse_workflow(source: &str) -> Result<WorkflowSource, DslError> {
    let mut cursor = Cursor::new(source);
    cursor.skip_ws_comments();

    let keyword = cursor.parse_ident()?;
    if keyword != "workflow" {
        return Err(cursor.error("expected `workflow`"));
    }

    let id = cursor.parse_ident()?;
    cursor.expect_char('{')?;
    parse_body(cursor, id)
}

fn parse_body(mut cursor: Cursor<'_>, id: String) -> Result<WorkflowSource, DslError> {
    let mut title = None;
    let mut body = WorkflowBody {
        schema_version: LUA_SCHEMA_VERSION,
        roles: Vec::new(),
        vars: BTreeMap::new(),
        initial_stage: None,
        stages: Vec::new(),
    };

    loop {
        cursor.skip_ws_comments();
        if cursor.consume_char('}') {
            break;
        }
        if cursor.is_eof() {
            return Err(cursor.error("unterminated workflow block"));
        }

        let keyword = cursor.parse_ident()?;
        match keyword.as_str() {
            "title" => title = Some(cursor.parse_string()?),
            "schema_version" => {
                let version = cursor.parse_integer()?;
                if version != i64::from(LUA_SCHEMA_VERSION) {
                    return Err(
                        cursor.error(format!("unsupported workflow schema version {version}"))
                    );
                }
            }
            "initial" => body.initial_stage = Some(cursor.parse_ident()?),
            "role" => {
                let name = cursor.parse_ident()?;
                let kind = match cursor.parse_ident()?.as_str() {
                    "agent" => RoleKind::Agent,
                    "human" => RoleKind::Human,
                    other => {
                        return Err(cursor.error(format!(
                            "role kind must be `agent` or `human`, found `{other}`"
                        )));
                    }
                };
                let assignment = cursor.parse_ident()?;
                body.roles
                    .push(crate::RoleSpec::new(name, kind, assignment));
            }
            "var" => {
                let (name, spec) = parse_var(&mut cursor)?;
                if body.vars.insert(name.clone(), spec).is_some() {
                    return Err(cursor.error(format!("duplicate workflow variable `{name}`")));
                }
            }
            "stage" => body.stages.push(parse_stage(&mut cursor)?),
            other => {
                return Err(cursor.error(format!("unknown workflow keyword `{other}`")));
            }
        }
    }

    Ok(WorkflowSource {
        id: id.clone(),
        title: title.unwrap_or(id),
        body,
    })
}

fn parse_stage(cursor: &mut Cursor<'_>) -> Result<WorkflowStage, DslError> {
    let name = cursor.parse_ident()?;
    cursor.expect_char('{')?;

    let mut stage = WorkflowStage {
        name,
        active_roles: Vec::new(),
        vars: BTreeMap::new(),
        operations: Vec::new(),
        events: Vec::new(),
        created: Vec::new(),
        wait_for_children: None,
        wait_for_children_max_active: None,
        wait_for_children_setting: None,
        actions: Vec::new(),
        transitions: Vec::new(),
        reject_to: None,
        retry_to: None,
    };

    loop {
        cursor.skip_ws_comments();
        if cursor.consume_char('}') {
            break;
        }
        if cursor.is_eof() {
            return Err(cursor.error("unterminated stage block"));
        }

        let keyword = cursor.parse_ident()?;
        match keyword.as_str() {
            "active" => loop {
                stage.active_roles.push(cursor.parse_ident()?);
                cursor.skip_ws_comments();
                if !cursor.consume_char(',') {
                    break;
                }
            },
            "var" => {
                let (name, spec) = parse_var(cursor)?;
                if stage.vars.insert(name.clone(), spec).is_some() {
                    return Err(cursor.error(format!("duplicate stage variable `{name}`")));
                }
            }
            "operation" => {
                let name = cursor.parse_ident()?;
                let display_name = cursor.parse_string()?;
                let description = cursor.parse_string()?;
                let by = cursor.parse_ident()?;
                if by != "by" {
                    return Err(cursor.error("operation requires `by <role>`"));
                }
                let mut roles = vec![cursor.parse_ident()?];
                loop {
                    cursor.skip_ws_comments();
                    if !cursor.consume_char(',') {
                        break;
                    }
                    roles.push(cursor.parse_ident()?);
                }
                let action = cursor.parse_optional_lua_block()?.unwrap_or_default();
                stage.operations.push(OperationSpec {
                    name,
                    display_name,
                    description,
                    roles,
                    action,
                });
            }
            "event" => {
                let event = parse_event_kind(cursor)?;
                let action = cursor.parse_optional_lua_block()?.unwrap_or_default();
                stage.events.push(EventSpec { event, action });
            }
            "action" => {
                let when = cursor.take_until_lua_block()?;
                let run = cursor.parse_lua_block()?;
                stage.actions.push(ActionSpec { when, run });
            }
            "wait_for_children" => {
                // `wait_for_children(max_active: 4) { ... }` runs the body
                // once at most four children are still active. Without the
                // argument it waits for every child, the original behaviour.
                let mut max_active = None;
                let mut setting = None;
                if cursor.consume_char('(') {
                    let key = cursor.parse_ident()?;
                    cursor.expect_char(':')?;
                    match key.as_str() {
                        "max_active" => {
                            let limit = cursor.parse_integer()?;
                            let Ok(limit) = u32::try_from(limit) else {
                                return Err(
                                    cursor.error("max_active must be a non-negative integer")
                                );
                            };
                            max_active = Some(limit);
                        }
                        "setting" => {
                            setting = Some(cursor.parse_ident()?);
                        }
                        other => {
                            return Err(cursor
                                .error(format!("unknown wait_for_children argument `{other}`")));
                        }
                    }
                    cursor.expect_char(')')?;
                }
                let run = cursor.parse_lua_block()?;
                if stage.wait_for_children.replace(run).is_some() {
                    return Err(cursor.error("duplicate wait_for_children declaration"));
                }
                stage.wait_for_children_max_active = max_active;
                stage.wait_for_children_setting = setting;
            }
            "created" => {
                cursor.expect_char('{')?;
                loop {
                    cursor.skip_ws_comments();
                    if cursor.consume_char('}') {
                        break;
                    }
                    let effect = cursor.parse_ident()?;
                    match effect.as_str() {
                        "set_state" => {
                            let state = cursor.parse_ident()?;
                            let state = match state.as_str() {
                                "pending" => crate::TaskState::Pending,
                                "in_progress" => crate::TaskState::InProgress,
                                "failed" => crate::TaskState::Failed,
                                other => {
                                    return Err(
                                        cursor.error(format!("unknown set_state value `{other}`"))
                                    );
                                }
                            };
                            stage.created.push(CreatedEffect::SetState(state));
                        }
                        "create_child" => {
                            let workflow = cursor.parse_ident()?;
                            let title = cursor.parse_string()?;
                            stage.created.push(CreatedEffect::CreateChild(CreateChild {
                                workflow,
                                title: parse_title_template(&title).map_err(|message| {
                                    cursor.error(format!("invalid title template: {message}"))
                                })?,
                            }));
                        }
                        other => {
                            return Err(cursor.error(format!("unknown created effect `{other}`")));
                        }
                    }
                }
            }
            other => {
                return Err(cursor.error(format!("unknown stage keyword `{other}`")));
            }
        }
    }

    Ok(stage)
}

fn parse_var(cursor: &mut Cursor<'_>) -> Result<(String, VarSpec), DslError> {
    let name = cursor.parse_ident()?;
    cursor.expect_char(':')?;
    let type_name = cursor.parse_ident()?;
    let var_type = match type_name.as_str() {
        "bool" => VarType::Bool,
        "string" => VarType::String,
        "int" => VarType::Int,
        "actor_set" => VarType::ActorSet,
        other => return Err(cursor.error(format!("unknown variable type `{other}`"))),
    };
    let display_name = cursor.parse_string()?;
    let initial = if cursor.consume_char('=') {
        Some(cursor.parse_initial_value(&var_type)?)
    } else {
        None
    };
    let reset_on_retry = if cursor.peek_word("reset_on_retry") {
        cursor.parse_ident()?;
        true
    } else {
        false
    };

    Ok((
        name,
        VarSpec {
            var_type,
            display_name,
            initial,
            reset_on_retry,
        },
    ))
}

fn parse_event_kind(cursor: &mut Cursor<'_>) -> Result<EventKind, DslError> {
    let kind = cursor.parse_dotted_ident()?;
    match kind.as_str() {
        "task.created" => Ok(EventKind::TaskCreated),
        "task.state_changed" => Ok(EventKind::TaskStateChanged),
        "child.created" => Ok(EventKind::ChildCreated),
        "child.state_changed" => Ok(EventKind::ChildStateChanged),
        other => Err(cursor.error(format!("unknown event `{other}`"))),
    }
}

fn parse_title_template(source: &str) -> Result<super::title::TitleTemplate, String> {
    super::title::TitleTemplate::parse(source)
}

#[derive(Clone)]
struct Cursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn starts_with(&self, text: &str) -> bool {
        self.input[self.pos..].starts_with(text)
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

    fn expect_char(&mut self, expected: char) -> Result<(), DslError> {
        self.skip_ws_comments();
        match self.peek() {
            Some(ch) if ch == expected => {
                self.bump();
                Ok(())
            }
            Some(ch) => Err(self.error(format!("expected `{expected}`, found `{ch}`"))),
            None => Err(self.error(format!("expected `{expected}`, found end of input"))),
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

    fn parse_ident(&mut self) -> Result<String, DslError> {
        self.skip_ws_comments();
        let start = self.pos;
        let Some(first) = self.peek() else {
            return Err(self.error("expected identifier"));
        };
        if !(first.is_ascii_lowercase() || first == '_') {
            return Err(self.error(format!("expected identifier, found `{first}`")));
        }
        self.bump();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }
        Ok(self.input[start..self.pos].to_owned())
    }

    fn parse_dotted_ident(&mut self) -> Result<String, DslError> {
        let mut output = self.parse_ident()?;
        while self.peek() == Some('.') {
            self.bump();
            output.push('.');
            output.push_str(&self.parse_ident()?);
        }
        Ok(output)
    }

    fn parse_integer(&mut self) -> Result<i64, DslError> {
        self.skip_ws_comments();
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }
        self.input[start..self.pos]
            .parse()
            .map_err(|_| self.error("expected integer"))
    }

    fn parse_initial_value(&mut self, var_type: &VarType) -> Result<InitialValue, DslError> {
        self.skip_ws_comments();
        match var_type {
            VarType::Bool => {
                if self.peek_word("true") {
                    self.parse_ident()?;
                    Ok(InitialValue::Bool(true))
                } else if self.peek_word("false") {
                    self.parse_ident()?;
                    Ok(InitialValue::Bool(false))
                } else {
                    Err(self.error("expected `true` or `false`"))
                }
            }
            VarType::Int => Ok(InitialValue::Int(self.parse_integer()?)),
            VarType::String => Ok(InitialValue::String(self.parse_string()?)),
            VarType::ActorSet => {
                Err(self.error("actor_set variables cannot declare an initial value"))
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, DslError> {
        self.skip_ws_comments();
        if self.starts_with("\"\"\"") {
            return self.parse_triple_string();
        }
        if self.peek() != Some('"') {
            return Err(self.error("expected string"));
        }
        self.bump();
        let mut output = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error("unterminated string"));
            };
            match ch {
                '"' => return Ok(output),
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(self.error("unterminated string escape"));
                    };
                    match escaped {
                        '"' => output.push('"'),
                        '\\' => output.push('\\'),
                        'n' => output.push('\n'),
                        'r' => output.push('\r'),
                        't' => output.push('\t'),
                        other => {
                            return Err(self.error(format!("unsupported escape `\\{other}`")));
                        }
                    }
                }
                other => output.push(other),
            }
        }
    }

    fn parse_triple_string(&mut self) -> Result<String, DslError> {
        self.pos += 3;
        let start = self.pos;
        let Some(offset) = self.input[start..].find("\"\"\"") else {
            return Err(self.error("unterminated triple string"));
        };
        let end = start + offset;
        self.pos = end + 3;
        Ok(self.input[start..end].to_owned())
    }

    fn parse_optional_lua_block(&mut self) -> Result<Option<String>, DslError> {
        self.skip_ws_comments();
        if self.peek() == Some('{') {
            Ok(Some(self.parse_lua_block()?))
        } else {
            Ok(None)
        }
    }

    fn take_until_lua_block(&mut self) -> Result<String, DslError> {
        self.skip_ws_comments();
        let start = self.pos;
        let mut in_string = None;
        let mut escaped = false;

        while let Some(ch) = self.peek() {
            if let Some(quote) = in_string {
                self.bump();
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == quote {
                    in_string = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => {
                    in_string = Some(ch);
                    self.bump();
                }
                '{' => {
                    let text = self.input[start..self.pos].trim().to_owned();
                    if text.is_empty() {
                        return Err(self.error("action requires a condition"));
                    }
                    return Ok(text);
                }
                _ => {
                    self.bump();
                }
            }
        }

        Err(self.error("action requires a `{ ... }` Lua block"))
    }

    /// Read `{ ... }` with nested braces, Lua strings and Lua comments.
    fn parse_lua_block(&mut self) -> Result<String, DslError> {
        self.skip_ws_comments();
        if self.peek() != Some('{') {
            return Err(self.error("expected Lua block"));
        }
        self.bump();
        let start = self.pos;
        let mut depth = 1usize;
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut line_comment = false;
        let mut long_bracket: Option<usize> = None;

        while let Some(ch) = self.peek() {
            if let Some(level) = long_bracket {
                if self.starts_with(&format!("]{}]", "=".repeat(level))) {
                    for _ in 0..level + 2 {
                        self.bump();
                    }
                    long_bracket = None;
                } else {
                    self.bump();
                }
                continue;
            }
            if line_comment {
                self.bump();
                if ch == '\n' {
                    line_comment = false;
                }
                continue;
            }
            if let Some(current_quote) = quote {
                self.bump();
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == current_quote {
                    quote = None;
                }
                continue;
            }
            match ch {
                '-' if self.input[self.pos..].starts_with("--") => {
                    line_comment = true;
                    self.bump();
                    self.bump();
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    self.bump();
                }
                '[' => {
                    let rest = &self.input[self.pos..];
                    let level = rest[1..].chars().take_while(|ch| *ch == '=').count();
                    if rest[1 + level..].starts_with('[') {
                        long_bracket = Some(level);
                        for _ in 0..level + 2 {
                            self.bump();
                        }
                    } else {
                        self.bump();
                    }
                }
                '{' => {
                    depth += 1;
                    self.bump();
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.pos;
                        self.bump();
                        return Ok(self.input[start..end].trim().to_owned());
                    }
                    self.bump();
                }
                _ => {
                    self.bump();
                }
            }
        }

        Err(self.error("unterminated Lua block"))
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

    fn error(&self, message: impl Into<String>) -> DslError {
        let (line, column) = line_col(self.input, self.pos);
        DslError {
            line,
            column,
            message: message.into(),
        }
    }
}

fn line_col(input: &str, position: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut column = 1usize;
    for ch in input[..position.min(input.len())].chars() {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_lua_workflow() {
        let source = r#"
            workflow code_develop {
              title "Code development"
              initial develop

              role developer agent code_develop
              role acceptor human code_reviewer

              var attempts: int "Attempts" = 0 reset_on_retry

              stage develop {
                active developer
                var completed: bool "Completed"

                operation submit "Submit" "Work is ready" by developer {
                  vars.completed = true
                }

                event task.created {
                  vars.completed = false
                }

                created {
                  set_state in_progress
                }

                action vars.completed == true {
                  enter("review")
                }
              }

              stage review {
                active acceptor

                operation approve "Approve" "Approve and merge" by acceptor {
                  enter("ended")
                }

                action true {
                  enter("develop")
                }
              }
            }
        "#;

        let parsed = parse_workflow(source).expect("parse workflow");
        assert_eq!(parsed.id, "code_develop");
        assert_eq!(parsed.title, "Code development");
        assert_eq!(parsed.body.schema_version, LUA_SCHEMA_VERSION);
        assert_eq!(parsed.body.roles.len(), 2);
        assert_eq!(parsed.body.stages.len(), 2);

        let develop = parsed.body.stage("develop").expect("develop");
        assert_eq!(develop.active_roles, vec!["developer"]);
        assert_eq!(develop.actions.len(), 1);
        assert_eq!(develop.actions[0].when, "vars.completed == true");
        assert_eq!(develop.actions[0].run, "enter(\"review\")");
        assert_eq!(develop.created.len(), 1);

        let validation = super::super::validate::validate(&parsed.body, &|_| true);
        assert!(
            validation.is_valid(),
            "validation errors: {:?}",
            validation.errors
        );
    }

    #[test]
    fn validation_rejects_lua_that_does_not_compile() {
        let source = r#"
            workflow broken {
              stage work {
                action true {
                  if then end
                }
              }
            }
        "#;

        let parsed = parse_workflow(source).expect("parse workflow");
        let validation = super::super::validate::validate(&parsed.body, &|_| true);
        assert!(
            validation
                .errors
                .iter()
                .any(|issue| issue.code == "invalid_lua"),
            "expected invalid_lua, got {:?}",
            validation.errors
        );
    }

    #[test]
    fn rejects_unterminated_lua() {
        let source = r#"
            workflow broken {
              stage work {
                action true {
                  if true then
            }
        "#;

        assert!(parse_workflow(source).is_err());
    }

    #[test]
    fn parses_wait_for_children_max_active() {
        let source = r#"
            workflow wait_flow {
              title "Wait"
              initial waiting
              role coordinator agent custom

              stage waiting {
                wait_for_children(max_active: 4) {
                  enter("waiting")
                }
              }
            }
        "#;
        let parsed = parse_workflow(source).expect("parse wait workflow");
        let stage = parsed.body.stage("waiting").expect("waiting stage");
        assert_eq!(stage.wait_for_children_max_active, Some(4));
        assert!(stage.wait_for_children.is_some());
    }

    #[test]
    fn rejects_unknown_wait_for_children_argument() {
        let source = r#"
            workflow wait_flow {
              stage waiting {
                wait_for_children(limit: 4) {
                  enter("waiting")
                }
              }
            }
        "#;
        assert!(parse_workflow(source).is_err());
    }
}
