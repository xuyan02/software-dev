use super::validate::{ValidationIssue, is_valid_key};
use crate::{ChildState, TaskError};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_TITLE_TEMPLATE_LEN: usize = 500;
pub const MAX_GENERATED_TITLE_LEN: usize = 200;

/// Largest offset a `count_children('workflow') + N` expression may carry.
///
/// The offset is added to a count of children to number work items, so the useful range is
/// small and non-negative; anything else is a template mistake that used to render a negative
/// or wrapped number into a task title.
pub const MAX_TITLE_COUNT_OFFSET: i64 = 1_000;

/// A title template such as `"Iteration {count_children('iteration') + 1}"`.
///
/// It is serialized as its source string, so the AST stays human-readable and
/// version diffs show the template the author wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTemplate {
    raw: String,
    segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Text(String),
    TaskTitle,
    Count { workflow: String, offset: i64 },
}

pub struct TitleContext<'a> {
    pub task_id: Uuid,
    pub task_title: &'a str,
    /// The children storage already held. A count from the `tasks` table takes their rows, not
    /// these states; only a render without a connection falls back to them.
    pub stored_children: &'a [ChildState],
    /// The children this mutation created. The `tasks` table does not hold them yet, so a
    /// count from the table adds exactly these back.
    pub created_children: &'a [ChildState],
}

impl TitleTemplate {
    pub fn parse(raw: impl Into<String>) -> Result<Self, String> {
        let raw = raw.into();
        if raw.chars().count() > MAX_TITLE_TEMPLATE_LEN {
            return Err(format!(
                "title template is longer than {MAX_TITLE_TEMPLATE_LEN} characters"
            ));
        }
        let mut segments = Vec::new();
        let mut text = String::new();
        let mut chars = raw.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    text.push('{');
                }
                '}' if chars.peek() == Some(&'}') => {
                    chars.next();
                    text.push('}');
                }
                '{' => {
                    if !text.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut text)));
                    }
                    let mut expression = String::new();
                    let mut closed = false;
                    for inner in chars.by_ref() {
                        if inner == '}' {
                            closed = true;
                            break;
                        }
                        expression.push(inner);
                    }
                    if !closed {
                        return Err("unclosed { in title template".to_string());
                    }
                    segments.push(parse_expression(&expression)?);
                }
                '}' => return Err("unmatched } in title template".to_string()),
                other => text.push(other),
            }
        }
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Ok(Self { raw, segments })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Render using the in-memory children. Used by adapters without a
    /// database and by editor tests.
    pub fn render(&self, ctx: &TitleContext<'_>) -> Result<String, TaskError> {
        self.build(ctx.task_title, |workflow| {
            ctx.stored_children
                .iter()
                .chain(ctx.created_children)
                .filter(|child| child.workflow.as_str() == workflow)
                .count() as i64
        })
    }

    /// Render with counts from the caller's database connection. Without a
    /// connection this falls back to the in-memory children.
    pub async fn render_async(
        &self,
        ctx: &TitleContext<'_>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<String, TaskError> {
        let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
        for segment in &self.segments {
            let Segment::Count { workflow, .. } = segment else {
                continue;
            };
            if counts.contains_key(workflow.as_str()) {
                continue;
            }
            // The children this mutation created are not in the table yet, so the table is
            // asked only about the rest and the created ones are added on top.
            //
            // Only the created ones are counted here, never the stored snapshot: the
            // snapshot was read before the events this run is applying, and its answer is
            // not the table's - a child that was persisted (or changed state) in between
            // would be counted twice or with its previous state.
            let created: Vec<Uuid> = ctx
                .created_children
                .iter()
                .filter(|child| child.workflow.as_str() == workflow)
                .map(|child| child.task_id)
                .collect();
            let count = if let Some(conn) = conn.as_deref_mut() {
                let stored: i64 = sqlx::query_scalar(
                    "select count(*) from tasks where parent_id = $1 and workflow = $2 \
                     and not (id = any($3))",
                )
                .bind(ctx.task_id)
                .bind(workflow)
                .bind(&created)
                .fetch_one(&mut *conn)
                .await
                .map_err(|error| TaskError::Workflow(error.to_string()))?;
                // Titles are rendered for the children one stage creates, and those rows
                // are not in the table yet (`create_child` only adds them to the
                // aggregate). Counting rows alone gave two children of one stage the same
                // number, so `count_children('x') + 1` did not count.
                stored + created.len() as i64
            } else {
                ctx.stored_children
                    .iter()
                    .chain(ctx.created_children)
                    .filter(|child| child.workflow.as_str() == workflow)
                    .count() as i64
            };
            counts.insert(workflow.as_str(), count);
        }
        self.build(ctx.task_title, |workflow| {
            counts.get(workflow).copied().unwrap_or(0)
        })
    }

    fn build(&self, task_title: &str, count: impl Fn(&str) -> i64) -> Result<String, TaskError> {
        let mut title = String::new();
        for segment in &self.segments {
            match segment {
                Segment::Text(text) => title.push_str(text),
                Segment::TaskTitle => title.push_str(task_title),
                Segment::Count { workflow, offset } => {
                    // `parse_count` keeps the offset in `0..=MAX_TITLE_COUNT_OFFSET`, so the
                    // addition cannot overflow a count that fits in the table; the saturating
                    // add is the renderer's own guarantee rather than a parser promise.
                    title.push_str(&count(workflow).saturating_add(*offset).to_string());
                }
            }
        }
        if title.trim().is_empty() {
            return Err(TaskError::Workflow(
                "title template produced an empty title".to_string(),
            ));
        }
        if title.chars().count() > MAX_GENERATED_TITLE_LEN {
            return Err(TaskError::Workflow(format!(
                "title template produced a title longer than {MAX_GENERATED_TITLE_LEN} characters"
            )));
        }
        Ok(title)
    }

    /// Why this template could only fail to render, decided without a task or a count.
    ///
    /// `build` refuses an empty or over-long rendered title, but both depend on `task.title`
    /// and on the counts, which publish does not have. What the template itself already fixes
    /// can be decided here: a template with no `{task.title}` and no count segment whose text
    /// is blank renders an empty title every time, and one whose own text is longer than
    /// `MAX_GENERATED_TITLE_LEN` renders a title that long whatever the task and counts are.
    /// Both used to be reported only when a stage was entered, so a workflow could publish and
    /// then fail at run time on every entry.
    pub(crate) fn render_problem(&self) -> Option<(&'static str, String)> {
        let mut text = String::new();
        let mut fills = false;
        for segment in &self.segments {
            match segment {
                Segment::Text(value) => text.push_str(value),
                Segment::TaskTitle | Segment::Count { .. } => fills = true,
            }
        }
        if !fills && text.trim().is_empty() {
            return Some((
                "empty_title",
                "title template renders an empty title; add text, {task.title} or a count"
                    .to_string(),
            ));
        }
        if text.chars().count() > MAX_GENERATED_TITLE_LEN {
            return Some((
                "title_too_long",
                format!(
                    "title template's own text is longer than {MAX_GENERATED_TITLE_LEN} characters, so the rendered title is refused at run time"
                ),
            ));
        }
        None
    }

    /// The workflow ids this template counts (`{count_children('...')}`), in source order.
    ///
    /// `create_child.title` checks them through `validate`, which publish reaches with the
    /// workflow directory. A `create_issue` `title` / `task_title` is a script string literal
    /// instead: the same parser reads it at publish, but nothing checked its ids, so an unknown
    /// id was accepted and rendered as 0 for as long as the workflow lived (`render_async`
    /// counts rows, it does not resolve the workflow). The script checker holds that same
    /// directory and applies the same rule to `count_children(...)` expressions, so it needs
    /// the ids the template carries.
    pub(crate) fn counted_workflows(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Count { workflow, .. } => Some(workflow.as_str()),
            Segment::Text(_) | Segment::TaskTitle => None,
        })
    }

    pub(crate) fn validate(
        &self,
        is_known: &dyn Fn(&str) -> bool,
        path: &str,
        errors: &mut Vec<ValidationIssue>,
    ) {
        // The path is the template itself: the author edits it as one string, and the segment
        // paths below address only the count segments publish can name individually.
        if let Some((code, message)) = self.render_problem() {
            errors.push(ValidationIssue::error(path, code, message));
        }
        for (index, segment) in self.segments.iter().enumerate() {
            let segment_path = format!("{path}.segments[{index}]");
            match segment {
                Segment::Text(_) | Segment::TaskTitle => {}
                Segment::Count { workflow, .. } => {
                    if !is_valid_key(workflow) {
                        errors.push(ValidationIssue::error(
                            &segment_path,
                            "invalid_workflow_id",
                            format!(
                                "count_children argument {workflow:?} is not a valid workflow id"
                            ),
                        ));
                    } else if !is_known(workflow) {
                        errors.push(ValidationIssue::error(
                            &segment_path,
                            "unknown_workflow",
                            format!("count_children references unknown workflow {workflow:?}"),
                        ));
                    }
                }
            }
        }
    }
}

impl serde::Serialize for TitleTemplate {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> serde::Deserialize<'de> for TitleTemplate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

fn parse_expression(expression: &str) -> Result<Segment, String> {
    match expression.trim() {
        "task.title" => Ok(Segment::TaskTitle),
        other => parse_count(other),
    }
}

fn parse_count(expression: &str) -> Result<Segment, String> {
    let rest = expression
        .strip_prefix("count_children(")
        .ok_or_else(|| format!("unsupported title expression {{{expression}}}"))?;
    let close = rest
        .find(')')
        .ok_or_else(|| "count_children is missing )".to_string())?;
    let argument = rest[..close].trim();
    let workflow = argument
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .ok_or_else(|| "count_children argument must be a quoted workflow id".to_string())?;
    if !is_valid_key(workflow) {
        return Err(format!("invalid workflow id {workflow:?}"));
    }
    let tail = rest[close + 1..].trim();
    let offset = if tail.is_empty() {
        0
    } else {
        let number = tail
            .strip_prefix('+')
            .ok_or_else(|| "only integer addition is supported in title expressions".to_string())?
            .trim();
        // `+ -5` parses as `-5`, and the offset is added to a count of children: a negative
        // offset renders `Iteration -4` into a task title (which is how work items are told
        // apart), and a value near `i64::MAX` overflows that addition. Both are refused here,
        // where the template is parsed, with the same range the renderer can add in.
        let offset = number
            .parse::<i64>()
            .map_err(|_| format!("invalid integer {number:?} in title expression"))?;
        if !(0..=MAX_TITLE_COUNT_OFFSET).contains(&offset) {
            return Err(format!(
                "count_children offset must be between 0 and {MAX_TITLE_COUNT_OFFSET}, not {offset}"
            ));
        }
        offset
    };
    Ok(Segment::Count {
        workflow: workflow.to_string(),
        offset,
    })
}
