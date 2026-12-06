import { useState } from 'react';

import {
  MAX_TITLE_COUNT_OFFSET,
  MAX_TITLE_TEMPLATE_LEN,
  isKey,
  parseTitle,
  serializeTitle,
  refusedTitleSegment,
  titleCountIdProblem,
  titleCountOffsetProblem,
  titleSourceLength,
  titleTemplateProblem,
  titleTextWithinBudget,
  type RefusedTitleSegment,
  type TitleSegment,
} from './model';
import type { ValidationIssue } from './types';

const FIELD_OPTIONS = ['task.title'] as const;

/**
 * A title template, one control per segment.
 *
 * The template is the half of a `create_child` effect that a draft saves as it stands while
 * publish still refuses it: `validate.rs` reports a count segment at
 * `stages[i].created[j].create_child.title.segments[k]` (`unknown_workflow` /
 * `invalid_workflow_id`), and the segments are the only place that can say so. Every count
 * segment therefore carries `data-field="created-title-segment:<k>"` - the same `k` the server
 * addresses - and the reason validation gave for it (`issues`), so the segment that is wrong is
 * locatable and explains itself instead of leaving the whole template looking fine. A template
 * this editor cannot parse has no segments to address, hence the one raw field.
 *
 * The template's own limits do not belong to any segment. `MAX_TITLE_TEMPLATE_LEN` and
 * `MAX_TITLE_COUNT_OFFSET` are `TitleTemplate::parse` rules, and a `create_child` title is
 * parsed while the body is deserialized: an over-long template, an id that is not a key or a
 * bigger offset saves nothing at all (422, no field named). An empty or over-long rendered
 * title, by contrast, is a publish error (`empty_title` / `title_too_long`). So the text field
 * stops at the source budget, the offset field keeps the last whole offset the parser accepts
 * (`titleCountOffsetProblem`) and the count id field keeps the last id it accepts
 * (`titleCountIdProblem`), and whatever problem remains is shown on the template
 * (`titleTemplateProblem`, plus the reason publish gave).
 *
 * `create_issue.title` / `task_title` are script string literals, not this component's field:
 * the body keeps them as text, so their template bounds are not a request-boundary rule -
 * publish reports them as `script_invalid_title` (syntax / bounds / an unrenderable title) and
 * `script_unknown_workflow` (a `count_children` id the workflow directory does not know). This
 * editor's closing is about `create_child.title` only.
 */
export function TitleEditor({
  value,
  onChange,
  workflowIds,
  issues,
  problem: storedProblem,
}: {
  value: string;
  onChange(value: string): void;
  workflowIds: string[];
  /**
   * Why publish refuses a count segment, by segment index. The caller passes the issue itself
   * (`code` included); the segment decides from `code` and its own current value whether the
   * rule still applies, so nothing here depends on the wording of `message`.
   */
  issues?: ReadonlyMap<number, ValidationIssue>;
  /** Why publish refuses the template itself (`empty_title` / `title_too_long`). */
  problem?: string | null;
}) {
  // The value the author typed but `TitleTemplate::parse` would refuse: held outside the template
  // so the segment keeps its storable value, and named here so the field itself can say why. The
  // record carries the template it happened in, because the reason belongs to that one template:
  // another entry effect - or this template after an undo - can carry the same id or offset at
  // the same index without having been edited (`refusedTitleSegment`).
  const [refused, setRefused] = useState<RefusedTitleSegment | null>(null);
  const segments = parseTitle(value);
  if (!segments) {
    return (
      <div className="title-editor">
        <p className="error-text">
          无法解析标题模板：<code>{value}</code>
        </p>
        <input
          value={value}
          data-field="created-title"
          aria-invalid
          maxLength={MAX_TITLE_TEMPLATE_LEN}
          onChange={(event) => onChange(event.target.value)}
          aria-label="标题模板"
        />
      </div>
    );
  }
  const update = (next: TitleSegment[]) => {
    setRefused(null);
    onChange(serializeTitle(next));
  };
  // The template's own problem, shown on the template itself: publish reports the empty /
  // over-long rendered title, the parser-only bounds are prevented at the inputs.
  const problem = titleTemplateProblem(value) ?? storedProblem ?? null;
  // How much source is left, and whether one more segment still keeps the source within
  // `MAX_TITLE_TEMPLATE_LEN`. The source is what the parser bounds, so the add buttons stop at
  // the same limit the text field does; a text segment of its own costs nothing, but it has
  // nowhere to grow once the room is gone.
  const room = MAX_TITLE_TEMPLATE_LEN - titleSourceLength(segments);
  const fits = (addition: TitleSegment): boolean =>
    titleSourceLength([...segments, addition]) <= MAX_TITLE_TEMPLATE_LEN;
  // The reason for this segment. `path` (its index) decides *which* segment the issue is
  // about and `code` decides which rule, so the text is only ever displayed: matching
  // `"<id>"` inside the message made the field's warning depend on how the server rendered
  // the id (`{:?}`), and a wording change silently hid it. The rule itself is re-checked
  // against the current value so an issue from the previous validation round does not sit
  // under an id the author has already corrected.
  const reasonFor = (segment: TitleSegment, index: number): string | null => {
    if (segment.kind !== 'count') return null;
    const issue = issues?.get(index);
    if (issue === undefined) return null;
    switch (issue.code) {
      case 'invalid_workflow_id':
        return isKey(segment.workflow) ? null : issue.message;
      case 'unknown_workflow':
        return isKey(segment.workflow) && !workflowIds.includes(segment.workflow)
          ? issue.message
          : null;
      default:
        return null;
    }
  };
  // `empty_title` names the template itself, and an empty template has no control to focus: with
  // no segment the container is the target (`tabIndex={-1}`, not in the tab order, with a name for
  // screen readers), which is how `active-roles` / `stage-copies` take a locating click as well.
  // With any segment the container stays out of the tab order, so locating a `title_too_long` -
  // which always has a text input - still lands on that input.
  return (
    <div
      className="title-editor"
      data-field="created-title"
      tabIndex={segments.length === 0 ? -1 : undefined}
      role={segments.length === 0 ? 'group' : undefined}
      aria-label={segments.length === 0 ? '标题模板' : undefined}
    >
      {segments.map((segment, index) => {
        const reason = reasonFor(segment, index);
        // The value this segment was just given that the parser would refuse; not written into
        // the template, so the field can say why instead of turning the template unparseable. It
        // is shown on the segment of the template it was refused in, not on any segment that
        // happens to carry the same id or offset.
        const refusedId = refusedTitleSegment(refused, value, index, 'id');
        const refusedOffset = refusedTitleSegment(refused, value, index, 'offset');
        return (
          <div className="title-segment" key={index}>
            {segment.kind === 'text' && (
              <input
                value={segment.text}
                placeholder="文本"
                onChange={(event) => {
                  const copy = [...segments];
                  copy[index] = {
                    kind: 'text',
                    // The source, not this field, is what the parser bounds: the budget keeps
                    // the template storable while the author types or pastes.
                    text: titleTextWithinBudget(
                      segments,
                      index,
                      event.target.value,
                    ),
                  };
                  update(copy);
                }}
              />
            )}
            {segment.kind === 'field' && (
              <select
                value={segment.field}
                onChange={(event) => {
                  const copy = [...segments];
                  copy[index] = {
                    kind: 'field',
                    field: event.target.value as (typeof FIELD_OPTIONS)[number],
                  };
                  update(copy);
                }}
              >
                {FIELD_OPTIONS.map((field) => (
                  <option key={field} value={field}>
                    {field}
                  </option>
                ))}
              </select>
            )}
            {segment.kind === 'count' && (
              <>
                <span className="hint">count_children(</span>
                <input
                  value={segment.workflow}
                  list="workflow-ids"
                  aria-label="子流程 id"
                  data-field={`created-title-segment:${index}`}
                  aria-invalid={
                    reason !== null || refusedId !== null || undefined
                  }
                  onChange={(event) => {
                    const workflow = event.target.value;
                    // The parser reads this id as it is written, and it decides whether the
                    // template can be stored at all: an id that is not a key, or one that pushes
                    // the source past `MAX_TITLE_TEMPLATE_LEN`, would leave the author with an
                    // unparseable template (raw fallback here, 422 on save). So the field keeps
                    // the last id that is storable and names the reason for the refused one.
                    const problem = titleCountIdProblem(
                      segments,
                      index,
                      workflow,
                    );
                    if (problem !== null) {
                      setRefused({
                        template: value,
                        field: 'id',
                        index,
                        reason: problem,
                      });
                      return;
                    }
                    const copy = [...segments];
                    copy[index] = { ...segment, workflow };
                    update(copy);
                  }}
                />
                <span className="hint">) +</span>
                {(refusedId ?? reason) !== null && (
                  <span className="error-text">{refusedId ?? reason}</span>
                )}
                <input
                  type="number"
                  min={0}
                  max={MAX_TITLE_COUNT_OFFSET}
                  step={1}
                  value={segment.offset}
                  aria-label="偏移"
                  aria-invalid={refusedOffset !== null || undefined}
                  onChange={(event) => {
                    // `parse_count` reads the offset as an integer in
                    // `0..=MAX_TITLE_COUNT_OFFSET` while the body is deserialized, and a number
                    // input also accepts `1.5` / `1e3` / a cleared field: writing one of those
                    // would leave the author with a template the server cannot store (raw
                    // fallback here, 422 on save). So the field keeps the last storable offset
                    // and names the reason, the way the id field above does.
                    const problem = titleCountOffsetProblem(
                      segments,
                      index,
                      event.target.value,
                    );
                    if (problem !== null) {
                      setRefused({
                        template: value,
                        field: 'offset',
                        index,
                        reason: problem,
                      });
                      return;
                    }
                    const copy = [...segments];
                    copy[index] = {
                      ...segment,
                      offset: Number(event.target.value),
                    };
                    update(copy);
                  }}
                />
                {refusedOffset !== null && (
                  <span className="error-text">{refusedOffset}</span>
                )}
              </>
            )}
            <button
              type="button"
              className="icon"
              title="删除片段"
              onClick={() => update(segments.filter((_, i) => i !== index))}
            >
              ×
            </button>
          </div>
        );
      })}
      <div className="title-add">
        <button
          type="button"
          className="link"
          disabled={room <= 0}
          title={
            room > 0
              ? '添加文本片段'
              : `标题模板最多 ${MAX_TITLE_TEMPLATE_LEN} 个字符，已没有空间再添加片段`
          }
          onClick={() => update([...segments, { kind: 'text', text: '' }])}
        >
          + 文本
        </button>
        <button
          type="button"
          className="link"
          disabled={!fits({ kind: 'field', field: 'task.title' })}
          title={
            fits({ kind: 'field', field: 'task.title' })
              ? '添加 {task.title}'
              : `标题模板最多 ${MAX_TITLE_TEMPLATE_LEN} 个字符，已没有空间再添加片段`
          }
          onClick={() =>
            update([...segments, { kind: 'field', field: 'task.title' }])
          }
        >
          + 字段
        </button>
        <button
          type="button"
          className="link"
          disabled={
            workflowIds.length === 0 ||
            !fits({ kind: 'count', workflow: workflowIds[0] ?? '', offset: 1 })
          }
          title={
            workflowIds.length === 0
              ? '没有可引用的流程 id，暂时无法添加计数'
              : `标题模板最多 ${MAX_TITLE_TEMPLATE_LEN} 个字符，已没有空间再添加片段`
          }
          onClick={() =>
            update([
              ...segments,
              {
                kind: 'count',
                workflow: workflowIds[0] ?? '',
                offset: 1,
              },
            ])
          }
        >
          + 计数
        </button>
      </div>
      {workflowIds.length === 0 && (
        <p className="hint">没有可引用的流程 id，暂时无法添加计数。</p>
      )}
      {problem !== null && <p className="error-text">{problem}</p>}
      <pre className="title-preview">{value}</pre>
    </div>
  );
}
