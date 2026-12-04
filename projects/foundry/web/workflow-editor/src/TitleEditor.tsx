import {
  MAX_TITLE_COUNT_OFFSET,
  MAX_TITLE_TEMPLATE_LEN,
  parseTitle,
  serializeTitle,
  titleSourceLength,
  titleTemplateProblem,
  titleTextWithinBudget,
  type TitleSegment,
} from './model';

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
 * `MAX_TITLE_COUNT_OFFSET` are `TitleTemplate::parse` rules, and the body is parsed while the
 * request is deserialized: an over-long template or a bigger offset saves nothing at all (422,
 * no field named), while an empty or over-long rendered title is a publish error (`empty_title`
 * / `title_too_long`). So the text field stops at the source budget and the offset field stops
 * at the parser's maximum, and whatever problem remains is shown on the template
 * (`titleTemplateProblem`, plus the reason publish gave for it).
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
   * Why publish refuses a count segment, by segment index. The caller passes the server's own
   * message only while the segment still carries the id that message names, so an issue from
   * the last saved version cannot sit under a value the author has already changed.
   */
  issues?: ReadonlyMap<number, string>;
  /** Why publish refuses the template itself (`empty_title` / `title_too_long`). */
  problem?: string | null;
}) {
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
  const update = (next: TitleSegment[]) => onChange(serializeTitle(next));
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
  // The reason for this segment, kept only while it still carries the id the message names.
  const reasonFor = (segment: TitleSegment, index: number): string | null => {
    if (segment.kind !== 'count') return null;
    const reason = issues?.get(index);
    return reason !== undefined && reason.includes(`"${segment.workflow}"`)
      ? reason
      : null;
  };
  return (
    <div className="title-editor" data-field="created-title">
      {segments.map((segment, index) => {
        const reason = reasonFor(segment, index);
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
                  aria-invalid={reason !== null || undefined}
                  onChange={(event) => {
                    const copy = [...segments];
                    copy[index] = { ...segment, workflow: event.target.value };
                    update(copy);
                  }}
                />
                <span className="hint">) +</span>
                {segment.workflow === '' && (
                  <span className="error-text">请填写流程 id</span>
                )}
                {segment.workflow !== '' && reason !== null && (
                  <span className="error-text">{reason}</span>
                )}
                <input
                  type="number"
                  min={0}
                  max={MAX_TITLE_COUNT_OFFSET}
                  value={segment.offset}
                  aria-label="偏移"
                  onChange={(event) => {
                    const copy = [...segments];
                    copy[index] = {
                      ...segment,
                      // `parse_count` refuses an offset above `MAX_TITLE_COUNT_OFFSET` while
                      // deserializing the body, so the field cannot go past it either.
                      offset: Math.min(
                        MAX_TITLE_COUNT_OFFSET,
                        Math.max(0, Number(event.target.value) || 0),
                      ),
                    };
                    update(copy);
                  }}
                />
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
