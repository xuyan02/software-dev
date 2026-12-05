use super::graph::{CapsuleKind, EdgeDef, EdgeTarget, GraphDef, LibraryDef, NodeInstanceDef};
use super::node::{FnNodeDef, FnScript, LlmNodeDef, NodeDef, SystemPrompt};
use crate::schema::{SchemaDef, SchemaId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use template_core::{Condition, ValueExpr};

#[derive(Debug, thiserror::Error)]
#[error("line {line}, column {column}: {message}")]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

pub fn parse_graph(source: &str, path: PathBuf) -> Result<GraphDef, ParseError> {
    let parsed = parse_file(source, path.clone())?;

    Ok(GraphDef {
        source: path,
        imports: parsed.imports,
        capsules: parsed.capsules,
        schemas: parsed.schemas,
        node_defs: parsed.node_defs,
        nodes: parsed.nodes,
        edges: parsed.edges,
        entry: parsed.entry,
        exit: parsed.exit,
    })
}

pub fn parse_library(source: &str, path: PathBuf) -> Result<LibraryDef, ParseError> {
    let parsed = parse_file(source, path.clone())?;

    if !parsed.nodes.is_empty() {
        return Err(ParseError {
            line: 1,
            column: 1,
            message: "library files cannot declare nodes".to_owned(),
        });
    }
    if !parsed.edges.is_empty() {
        return Err(ParseError {
            line: 1,
            column: 1,
            message: "library files cannot declare edges".to_owned(),
        });
    }
    if parsed.entry.is_some() {
        return Err(ParseError {
            line: 1,
            column: 1,
            message: "library files cannot declare entry".to_owned(),
        });
    }
    if parsed.exit.is_some() {
        return Err(ParseError {
            line: 1,
            column: 1,
            message: "library files cannot declare exit".to_owned(),
        });
    }
    if !parsed.capsules.is_empty() {
        return Err(ParseError {
            line: 1,
            column: 1,
            message: "library files cannot declare capsules".to_owned(),
        });
    }

    Ok(LibraryDef {
        source: path,
        imports: parsed.imports,
        schemas: parsed.schemas,
        node_defs: parsed.node_defs,
    })
}

struct ParsedFile {
    imports: Vec<String>,
    capsules: Vec<CapsuleKind>,
    schemas: Vec<SchemaDef>,
    node_defs: Vec<Arc<dyn NodeDef>>,
    nodes: Vec<NodeInstanceDef>,
    edges: Vec<EdgeDef>,
    entry: Option<String>,
    exit: Option<SchemaId>,
}

fn parse_file(source: &str, path: PathBuf) -> Result<ParsedFile, ParseError> {
    let mut cursor = Cursor::new(source);
    let mut parsed = ParsedFile {
        imports: Vec::new(),
        capsules: Vec::new(),
        schemas: Vec::new(),
        node_defs: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        entry: None,
        exit: None,
    };

    loop {
        cursor.skip_ws_comments();

        if cursor.is_eof() {
            break;
        }

        let keyword = cursor.parse_ident()?;

        match keyword.as_str() {
            "import" => {
                parsed.imports.push(cursor.parse_quoted_string()?);
            }
            "capsule" => loop {
                let name = cursor.parse_ident()?;
                let capsule = CapsuleKind::parse(&name)
                    .ok_or_else(|| cursor.error(format!("unknown capsule `{name}`")))?;
                if parsed.capsules.contains(&capsule) {
                    return Err(cursor.error(format!("duplicate capsule `{name}`")));
                }
                parsed.capsules.push(capsule);
                cursor.skip_ws_comments();
                if !cursor.consume_char(',') {
                    break;
                }
            },
            "schema" => {
                let name = cursor.parse_dotted_name()?;
                cursor.expect_char('{')?;
                let body = cursor.take_braced_body_after_open()?;
                let schema = SchemaDef::parse(&name, &body)
                    .map_err(|error| cursor.error(format!("schema `{name}`: {error}")))?;
                parsed.schemas.push(schema);
            }
            "def" => {
                let node_def = parse_node_def(&mut cursor, &path)?;
                parsed.node_defs.push(node_def);
            }
            "node" => {
                let definition = cursor.parse_dotted_name()?;
                let name = cursor.parse_local_name()?;
                parsed.nodes.push(NodeInstanceDef { definition, name });
            }
            "edge" => {
                parsed.edges.push(parse_edge(&mut cursor)?);
            }
            "entry" => {
                let name = cursor.parse_local_name()?;
                if parsed.entry.replace(name).is_some() {
                    return Err(cursor.error("duplicate entry declaration"));
                }
            }
            "exit" => {
                let schema = cursor.parse_dotted_name()?;
                if parsed.exit.replace(schema).is_some() {
                    return Err(cursor.error("duplicate exit declaration"));
                }
            }
            other => {
                return Err(cursor.error(format!("unknown top-level keyword `{other}`")));
            }
        }
    }

    Ok(parsed)
}

fn parse_node_def(cursor: &mut Cursor<'_>, path: &Path) -> Result<Arc<dyn NodeDef>, ParseError> {
    let kind = cursor.parse_ident()?;
    let name = cursor.parse_dotted_name()?;
    cursor.expect_char('{')?;

    match kind.as_str() {
        "llm" => parse_llm_node_def(cursor, name, path),
        "fn" => parse_fn_node_def(cursor, name),
        other => Err(cursor.error(format!("unknown node definition kind `{other}`"))),
    }
}

fn parse_llm_node_def(
    cursor: &mut Cursor<'_>,
    name: String,
    path: &Path,
) -> Result<Arc<dyn NodeDef>, ParseError> {
    let mut input_schemas = Vec::new();
    let mut output_schema = None;
    let mut llm_schema = None;
    let mut system_prompts = Vec::new();
    let mut user_prompts = Vec::new();
    let mut transform = None;

    loop {
        cursor.skip_ws_comments();

        if cursor.consume_char('}') {
            break;
        }

        let keyword = cursor.parse_ident()?;

        match keyword.as_str() {
            "input" => input_schemas.push(cursor.parse_dotted_name()?),
            "output" => {
                let value = cursor.parse_dotted_name()?;
                if output_schema.replace(value).is_some() {
                    return Err(cursor.error("duplicate output declaration"));
                }
            }
            "llm" => {
                let value = cursor.parse_dotted_name()?;
                if llm_schema.replace(value).is_some() {
                    return Err(cursor.error("duplicate llm declaration"));
                }
            }
            "system" => {
                system_prompts.push(parse_system_prompt(cursor, path)?);
            }
            "user" => {
                let schema = cursor.parse_dotted_name()?;
                let prompt = cursor.parse_triple_string()?;
                user_prompts.push((schema, prompt));
            }
            "transform" => {
                cursor.expect_char('{')?;
                let body = cursor.take_braced_body_after_open()?;
                let source = format!("{{{body}}}");
                let value = ValueExpr::parse(&source)
                    .map_err(|error| cursor.error(format!("invalid transform: {error}")))?;
                if transform.replace(value).is_some() {
                    return Err(cursor.error("duplicate transform declaration"));
                }
            }
            other => {
                return Err(cursor.error(format!("unknown llm node definition keyword `{other}`")));
            }
        }
    }

    let output_schema = output_schema
        .ok_or_else(|| cursor.error(format!("llm node `{name}` is missing output")))?;
    if system_prompts.is_empty() {
        return Err(cursor.error(format!("llm node `{name}` is missing system prompt")));
    }

    validate_input_schemas(cursor, &input_schemas)?;

    let mut seen_prompts = HashMap::new();
    for (schema, _) in &user_prompts {
        if !input_schemas.contains(schema) {
            return Err(cursor.error(format!(
                "user prompt references undeclared input schema `{schema}`"
            )));
        }
        if seen_prompts.insert(schema.clone(), ()).is_some() {
            return Err(cursor.error(format!("duplicate user prompt for schema `{schema}`")));
        }
    }

    if transform.is_some() && llm_schema.is_none() {
        return Err(cursor.error(format!(
            "llm node `{name}` has a transform but no llm schema"
        )));
    }

    Ok(Arc::new(LlmNodeDef {
        name,
        input_schemas,
        output_schema,
        llm_schema,
        system_prompts,
        user_prompts,
        transform,
    }))
}

fn parse_fn_node_def(
    cursor: &mut Cursor<'_>,
    name: String,
) -> Result<Arc<dyn NodeDef>, ParseError> {
    let mut input_schemas = Vec::new();
    let mut output_schema = None;
    let mut scripts = Vec::new();

    loop {
        cursor.skip_ws_comments();

        if cursor.consume_char('}') {
            break;
        }

        let keyword = cursor.parse_ident()?;

        match keyword.as_str() {
            "input" => input_schemas.push(cursor.parse_dotted_name()?),
            "output" => {
                let value = cursor.parse_dotted_name()?;
                if output_schema.replace(value).is_some() {
                    return Err(cursor.error("duplicate output declaration"));
                }
            }
            "script" => {
                let mut script_inputs = Vec::new();

                loop {
                    cursor.skip_ws_comments();

                    if cursor.starts_with("\"\"\"") {
                        break;
                    }

                    script_inputs.push(cursor.parse_dotted_name()?);
                    cursor.skip_ws_comments();

                    if !cursor.consume_char(',') {
                        break;
                    }
                }

                let source = cursor.parse_triple_string()?;
                scripts.push(FnScript {
                    input_schemas: script_inputs,
                    source,
                });
            }
            other => {
                return Err(cursor.error(format!("unknown fn node definition keyword `{other}`")));
            }
        }
    }

    let output_schema =
        output_schema.ok_or_else(|| cursor.error(format!("fn node `{name}` is missing output")))?;

    validate_input_schemas(cursor, &input_schemas)?;

    let mut coverage: HashMap<&str, usize> = HashMap::new();

    for script in &scripts {
        if script.input_schemas.is_empty() {
            return Err(cursor.error("script must declare at least one input schema"));
        }

        for schema in &script.input_schemas {
            if !input_schemas.contains(schema) {
                return Err(cursor.error(format!(
                    "script references undeclared input schema `{schema}`"
                )));
            }
            *coverage.entry(schema.as_str()).or_default() += 1;
        }
    }

    for schema in &input_schemas {
        match coverage.get(schema.as_str()).copied().unwrap_or(0) {
            0 => {
                return Err(cursor.error(format!(
                    "input schema `{schema}` is not covered by any script"
                )));
            }
            1 => {}
            count => {
                return Err(cursor.error(format!(
                    "input schema `{schema}` is covered by {count} scripts"
                )));
            }
        }
    }

    Ok(Arc::new(FnNodeDef {
        name,
        input_schemas,
        output_schema,
        scripts,
    }))
}

fn validate_input_schemas(cursor: &Cursor<'_>, inputs: &[SchemaId]) -> Result<(), ParseError> {
    if inputs.is_empty() {
        return Err(cursor.error("node definition must declare at least one input schema"));
    }

    let mut seen = HashMap::new();
    for schema in inputs {
        if seen.insert(schema.clone(), ()).is_some() {
            return Err(cursor.error(format!("duplicate input schema `{schema}`")));
        }
    }

    Ok(())
}

/// `system """..."""` is inline text; `system path/to/file.md` is a file.
/// A quoted path is also accepted for filenames with spaces.
fn parse_system_prompt(cursor: &mut Cursor<'_>, path: &Path) -> Result<SystemPrompt, ParseError> {
    cursor.skip_spaces();

    if cursor.starts_with("\"\"\"") {
        return Ok(SystemPrompt::Inline(cursor.parse_triple_string()?));
    }

    let file = if cursor.peek() == Some('"') {
        cursor.parse_quoted_string()?
    } else {
        cursor.parse_path_token()?
    };

    Ok(SystemPrompt::File(resolve_prompt_file(path, &file)))
}

/// A prompt file is relative to the definition file that named it, not to the
/// process working directory.
fn resolve_prompt_file(definition_path: &Path, file: &str) -> PathBuf {
    let file = PathBuf::from(file);

    if file.is_absolute() {
        file
    } else {
        definition_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(file)
    }
}

fn parse_edge(cursor: &mut Cursor<'_>) -> Result<EdgeDef, ParseError> {
    let from = cursor.parse_local_name()?;
    cursor.expect_char('-')?;
    cursor.expect_char('>')?;

    cursor.skip_ws_comments();
    let target_ident = cursor.parse_ident()?;
    let to = if target_ident == "exit" {
        EdgeTarget::Exit
    } else {
        validate_local_name(cursor, &target_ident)?;
        EdgeTarget::Node(target_ident)
    };

    cursor.skip_ws_comments();
    let condition = if cursor.peek_word("when") {
        cursor.parse_ident()?;
        let text = cursor.take_line();
        let text = text.trim();

        if text.is_empty() {
            return Err(cursor.error("when requires a condition"));
        }

        Some(
            Condition::parse(text)
                .map_err(|error| cursor.error(format!("invalid edge condition: {error}")))?,
        )
    } else {
        None
    };

    Ok(EdgeDef {
        from,
        to,
        condition,
    })
}

fn validate_local_name(cursor: &Cursor<'_>, name: &str) -> Result<(), ParseError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(cursor.error("empty local name"));
    };

    if !first.is_ascii_lowercase() {
        return Err(cursor.error(format!("invalid local name `{name}`")));
    }

    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_') {
        return Err(cursor.error(format!("invalid local name `{name}`")));
    }

    Ok(())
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

    /// Skip spaces on the current line, but not a newline. A bare path is
    /// one token on the same line as `system`.
    fn skip_spaces(&mut self) {
        while let Some(ch) = self.peek() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn parse_path_token(&mut self) -> Result<String, ParseError> {
        self.skip_spaces();
        let start = self.pos;

        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || ch == '#' {
                break;
            }
            self.bump();
        }

        if self.pos == start {
            return Err(self.error("expected a prompt file path"));
        }

        Ok(self.input[start..self.pos].to_owned())
    }

    fn expect_char(&mut self, expected: char) -> Result<(), ParseError> {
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

    fn parse_ident(&mut self) -> Result<String, ParseError> {
        self.skip_ws_comments();

        let start = self.pos;
        let Some(first) = self.peek() else {
            return Err(self.error("expected identifier"));
        };

        if !(first.is_ascii_alphabetic() || first == '_') {
            return Err(self.error(format!("expected identifier, found `{first}`")));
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

    fn parse_local_name(&mut self) -> Result<String, ParseError> {
        let name = self.parse_ident()?;
        validate_local_name(self, &name)?;
        Ok(name)
    }

    fn parse_dotted_name(&mut self) -> Result<String, ParseError> {
        self.skip_ws_comments();

        let mut output = String::new();

        loop {
            let start = self.pos;
            let Some(first) = self.peek() else {
                return Err(self.error("expected dotted name"));
            };

            if !first.is_ascii_lowercase() {
                return Err(self.error(format!("expected lowercase name segment, found `{first}`")));
            }

            self.bump();

            while let Some(ch) = self.peek() {
                if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                    self.bump();
                } else {
                    break;
                }
            }

            output.push_str(&self.input[start..self.pos]);

            if self.peek() == Some('.') {
                self.bump();
                output.push('.');
            } else {
                break;
            }
        }

        if !output.contains('.') {
            return Err(self.error(format!("expected dotted name, found `{output}`")));
        }

        Ok(output)
    }

    fn parse_quoted_string(&mut self) -> Result<String, ParseError> {
        self.skip_ws_comments();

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

    fn parse_triple_string(&mut self) -> Result<String, ParseError> {
        self.skip_ws_comments();

        if !self.starts_with("\"\"\"") {
            return Err(self.error("expected triple-quoted string"));
        }

        self.pos += 3;
        let start = self.pos;

        let Some(offset) = self.input[start..].find("\"\"\"") else {
            return Err(self.error("unterminated triple-quoted string"));
        };

        let end = start + offset;
        self.pos = end + 3;

        Ok(self.input[start..end].to_owned())
    }

    fn take_braced_body_after_open(&mut self) -> Result<String, ParseError> {
        let start = self.pos;
        let mut depth = 1usize;
        let mut in_string = false;
        let mut escaped = false;

        while let Some(ch) = self.bump() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }

                continue;
            }

            match ch {
                '"' => in_string = true,
                '#' => {
                    while let Some(next) = self.bump() {
                        if next == '\n' {
                            break;
                        }
                    }
                }
                '{' => depth += 1,
                '}' => {
                    depth -= 1;

                    if depth == 0 {
                        let end = self.pos - 1;
                        return Ok(self.input[start..end].to_owned());
                    }
                }
                _ => {}
            }
        }

        Err(self.error("unterminated `{ ... }` block"))
    }

    fn take_line(&mut self) -> String {
        let start = self.pos;
        let mut in_string = false;
        let mut escaped = false;

        while let Some(ch) = self.peek() {
            if in_string {
                self.bump();

                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }

                continue;
            }

            match ch {
                '"' => {
                    in_string = true;
                    self.bump();
                }
                '#' | '\n' => break,
                _ => {
                    self.bump();
                }
            }
        }

        self.input[start..self.pos].to_owned()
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

    fn error(&self, message: impl Into<String>) -> ParseError {
        let (line, column) = line_col(self.input, self.pos);
        ParseError {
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
    fn parses_a_graph_with_library_declarations() {
        let source = r#"
            import "libs/common.lib"

            schema foundry.code.task {
              "type": "object",
              "required": ["task_id"],
              "properties": {
                "task_id": { "type": "string" }
              }
            }

            def fn foundry.code.verify {
              input foundry.code.task
              output foundry.code.result
              script foundry.code.task """
              return { ok = true }
              """
            }

            def llm foundry.code.review.l2 {
              input foundry.code.task
              output foundry.code.result
              llm foundry.code.raw
              system """
              Review.
              """
              user foundry.code.task """
              {{input}}
              """
              transform {
                ok: true
              }
            }

            node foundry.code.verify verify
            node foundry.code.review.l2 review

            entry verify
            exit foundry.code.result

            edge verify -> review when output.ok
            edge review -> exit
        "#;

        let graph = parse_graph(source, PathBuf::from("main.graph")).expect("parse graph");

        assert_eq!(graph.imports, vec!["libs/common.lib"]);
        assert_eq!(graph.schemas.len(), 1);
        assert_eq!(graph.node_defs.len(), 2);
        assert_eq!(graph.nodes.len(), 2);
        assert_eq!(graph.edges.len(), 2);
        assert_eq!(graph.entry.as_deref(), Some("verify"));
        assert_eq!(graph.exit.as_deref(), Some("foundry.code.result"));
    }

    #[test]
    fn a_graph_declares_the_capsules_it_needs() {
        let source = r#"
            capsule shell, browser
            entry verify
            exit foundry.code.result
        "#;

        let graph = parse_graph(source, PathBuf::from("main.graph")).expect("parse graph");

        assert_eq!(
            graph.capsules,
            vec![CapsuleKind::Shell, CapsuleKind::Browser]
        );
    }

    #[test]
    fn a_capsule_cannot_be_declared_twice() {
        let source = r#"
            capsule shell, shell
            entry verify
            exit foundry.code.result
        "#;

        assert!(parse_graph(source, PathBuf::from("main.graph")).is_err());
    }

    #[test]
    fn an_unknown_capsule_is_rejected() {
        let source = r#"
            capsule shell, printer
            entry verify
            exit foundry.code.result
        "#;

        assert!(parse_graph(source, PathBuf::from("main.graph")).is_err());
    }

    #[test]
    fn a_library_cannot_declare_capsules() {
        let source = r#"
            capsule shell
        "#;

        assert!(parse_library(source, PathBuf::from("bad.lib")).is_err());
    }

    #[test]
    fn library_cannot_declare_nodes() {
        let source = r#"
            def fn foundry.code.verify {
              input foundry.code.task
              output foundry.code.result
              script foundry.code.task """
              return {}
              """
            }

            node foundry.code.verify verify
        "#;

        assert!(parse_library(source, PathBuf::from("bad.lib")).is_err());
    }

    #[test]
    fn an_llm_node_cannot_configure_tools() {
        let source = r#"
            def llm foundry.code.review {
              input foundry.code.task
              output foundry.code.result
              tools echo, search
              system """
              Review.
              """
            }
        "#;

        assert!(parse_graph(source, PathBuf::from("main.graph")).is_err());
    }

    #[test]
    fn llm_system_prompts_can_be_repeated_and_may_name_a_file() {
        let source = r#"
            def llm foundry.code.review {
              input foundry.code.task
              output foundry.code.result
              system """First."""
              system prompts/review.md
              system "prompts/with space.md"
              system """Third."""
            }
        "#;

        let path = PathBuf::from("/tmp/graph-lang-system/main.graph");
        let graph = parse_graph(source, path.clone()).expect("parse graph");
        let definition = graph.node_defs[0]
            .as_any()
            .downcast_ref::<LlmNodeDef>()
            .expect("an llm node");

        assert_eq!(
            definition.system_prompts,
            vec![
                SystemPrompt::Inline("First.".to_owned()),
                SystemPrompt::File(PathBuf::from("/tmp/graph-lang-system/prompts/review.md")),
                SystemPrompt::File(PathBuf::from(
                    "/tmp/graph-lang-system/prompts/with space.md",
                )),
                SystemPrompt::Inline("Third.".to_owned()),
            ]
        );
    }

    #[test]
    fn fn_scripts_must_cover_all_inputs_once() {
        let source = r#"
            def fn foundry.code.verify {
              input foundry.code.task
              input foundry.code.diff
              output foundry.code.result
              script foundry.code.task """
              return {}
              """
            }
        "#;

        assert!(parse_graph(source, PathBuf::from("main.graph")).is_err());
    }
}
