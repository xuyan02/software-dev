import { useRef, useState, type ReactNode } from 'react';
import { TitleEditor } from './TitleEditor';
import {
  ENDED_STAGE,
  EVENT_KINDS,
  ROLE_KIND_LABELS,
  ROLE_KINDS,
  activeRoleNames,
  activeRoleProblems,
  addCreated,
  addEvent,
  applyApprovalTemplate,
  approvalPattern,
  assignmentProblem,
  compactScript,
  declaredStages,
  descriptionProblem,
  displayNameProblem,
  effectDisplayLabel,
  effectKind,
  eventKindLabel,
  findStage,
  isKey,
  moveItem,
  operationNameInStageProblem,
  operationNameProblem,
  removeStage,
  removeStageCopies,
  renameStage,
  roleReferenceTargets,
  selectionAfterRoleDelete,
  selectionAfterRowDelete,
  selectionAfterRowMove,
  stageContents,
  stageCopies,
  stageCopySummary,
  stageIncomingReferences,
  stageIndex,
  stageNameProblem,
  taskStateLabel,
  updateEvent,
  updateOperation,
  updateStage,
  updateTransition,
  variableReferences,
  type ApprovalPattern,
  type EditOptions,
  type ReferenceTarget,
  type Selection,
  type StageCopyReference,
} from './model';
import { KeyInput } from './KeyInput';
import { VariablesEditor } from './VariablesEditor';
import type {
  CreatedEffect,
  EventSpec,
  OperationSpec,
  RoleKind,
  RoleSpec,
  SetState,
  TransitionSpec,
  Validation,
  ValidationIssue,
  WorkflowBody,
  WorkflowStage,
} from './types';

export type BodyUpdate = ((
  update: (body: WorkflowBody) => WorkflowBody,
  options?: EditOptions,
) => void);

const SET_STATES: SetState[] = ['pending', 'in_progress', 'failed'];

/**
 * One entry of the "可用" list under a script field: the label on the button and, when they
 * differ, the text inserted at the caret.
 */
interface ScriptToken {
  label: string;
  insert?: string;
  title?: string;
}

/** The two modes of a script field: `on` is an expression, every `action` is a program. */
type ScriptMode = 'program' | 'expression';

/**
 * The builtin functions that count a workflow's children. The compiler accepts all four in any
 * expression (crates/domain/src/task/script.rs), so every one of them is offered with each
 * visible workflow id.
 */
const SCRIPT_COUNT_FUNCTIONS = [
  'count_children',
  'count_active_children',
  'count_failed_children',
  'count_abandoned_children',
];

/**
 * `create_issue(...)` is a statement, so only a program field (`action`) can hold it, and it
 * takes named arguments: without a skeleton here its seven argument names would have to be
 * recalled from the RFC.
 */
const CREATE_ISSUE_TOKEN: ScriptToken = {
  label: 'create_issue(...)',
  insert: "create_issue(kind = 'bug', title = '标题')",
  title:
    '创建 issue：kind（feedback/bug/question/idea/task_request/incident）和 title 必填，可选 description、relation、pool、task_workflow、task_title。',
};

/** Variables, fields and builtins a script field of this scope and mode can name (§13.11). */
function scriptScope(
  body: WorkflowBody,
  stage: WorkflowStage,
  eventFields: string[],
  workflowIds: string[],
  mode: ScriptMode,
): ScriptToken[] {
  const labels = [
    ...Object.keys(body.vars),
    ...Object.keys(stage.vars),
    'result',
    'task.state',
    'task.title',
    ...body.roles.map((role) => `active_actors('${role.name}')`),
    ...workflowIds.flatMap((id) =>
      SCRIPT_COUNT_FUNCTIONS.map((name) => `${name}('${id}')`),
    ),
    ...eventFields,
  ];
  const tokens: ScriptToken[] = [];
  const seen = new Set<string>();
  for (const label of labels) {
    if (seen.has(label)) continue;
    seen.add(label);
    tokens.push({ label });
  }
  if (mode === 'program') tokens.push(CREATE_ISSUE_TOKEN);
  return tokens;
}

function eventFields(event: EventSpec): string[] {
  switch (event.event) {
    case 'task.created':
      return [];
    case 'task.state_changed':
      return ['event.state'];
    case 'child.created':
      return ['event.child.id', 'event.child.workflow', 'event.child.title'];
    case 'child.state_changed':
      return [
        'event.child.id',
        'event.child.workflow',
        'event.child.state',
        'event.child.result',
      ];
  }
}

function operationEventFields(): string[] {
  return ['event.actor'];
}

function ScriptInput({
  value,
  onChange,
  readOnly,
  label,
  rows = 4,
  field,
  tokens = [],
  hint,
  autoFocus,
}: {
  value: string;
  onChange(value: string): void;
  readOnly: boolean;
  label: string;
  rows?: number;
  field?: string;
  tokens?: ScriptToken[];
  hint?: string;
  autoFocus?: boolean;
}) {
  const ref = useRef<HTMLTextAreaElement | null>(null);

  if (readOnly) {
    return (
      <div className="doc-field">
        <span className="doc-label">{label}</span>
        <pre className="code-block">{value.trim() === '' ? '（空）' : value}</pre>
      </div>
    );
  }

  const insertAtCaret = (text: string) => {
    const element = ref.current;
    if (!element) {
      onChange(value + text);
      return;
    }
    const start = element.selectionStart ?? value.length;
    const end = element.selectionEnd ?? value.length;
    const next = value.slice(0, start) + text + value.slice(end);
    onChange(next);
    requestAnimationFrame(() => {
      element.focus();
      const position = start + text.length;
      element.setSelectionRange(position, position);
    });
  };

  return (
    <div className="field script-field">
      <label>
        {label}
        <textarea
          ref={ref}
          className="script-input"
          rows={rows}
          value={value}
          data-field={field}
          spellCheck={false}
          autoFocus={autoFocus}
          onChange={(event) => onChange(event.target.value)}
        />
      </label>
      {hint && <span className="hint">{hint}</span>}
      {tokens.length > 0 && (
        <div className="script-tokens" aria-label="可用变量和函数">
          <span className="hint">可用：</span>
          {tokens.map((token) => {
            const insert = token.insert ?? token.label;
            return (
              <button
                type="button"
                key={token.label}
                className="token"
                onClick={() => insertAtCaret(insert)}
                title={token.title ?? `插入 ${insert}`}
              >
                {token.label}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

function RowTools({
  index,
  count,
  onMove,
  onDelete,
  deleteLabel,
}: {
  index: number;
  count: number;
  onMove(delta: number): void;
  onDelete(): void;
  deleteLabel: string;
}) {
  return (
    <div className="row-actions">
      <button
        type="button"
        className="secondary"
        disabled={index === 0}
        onClick={() => onMove(-1)}
      >
        上移
      </button>
      <button
        type="button"
        className="secondary"
        disabled={index === count - 1}
        onClick={() => onMove(1)}
      >
        下移
      </button>
      <button type="button" className="danger" onClick={onDelete}>
        {deleteLabel}
      </button>
    </div>
  );
}

function DocField({
  label,
  children,
  code,
}: {
  label: string;
  children: ReactNode;
  code?: boolean;
}) {
  return (
    <div className="doc-field">
      <span className="doc-label">{label}</span>
      {code ? <pre className="code-block">{children}</pre> : <div>{children}</div>}
    </div>
  );
}

function DocChips({ values, empty }: { values: string[]; empty: string }) {
  if (values.length === 0) return <span className="hint">{empty}</span>;
  return (
    <span className="chip-row">
      {values.map((value) => (
        <span className="chip" key={value}>
          {value}
        </span>
      ))}
    </span>
  );
}

function OperationInspector({
  body,
  stage,
  index,
  operation,
  update,
  readOnly,
  workflowIds,
  onSelect,
}: {
  body: WorkflowBody;
  stage: WorkflowStage;
  index: number;
  operation: OperationSpec;
  update: BodyUpdate;
  readOnly: boolean;
  workflowIds: string[];
  onSelect(selection: Selection | null): void;
}) {
  const mutate = (
    change: (value: OperationSpec) => void,
    options?: EditOptions,
  ) =>
    update(
      (current) => updateOperation(current, stage.name, index, change),
      options,
    );
  const label = `操作 ${stage.name}/${operation.name}`;
  const invalidRoles = operation.roles.filter(
    (role) => !stage.active_roles.includes(role),
  );
  // The three required fields of an operation, each held to the rule publish enforces, so the
  // checks below and the rename path share one source instead of a local spelling per field.
  const nameProblem = operationNameInStageProblem(stage, operation.name, index);
  const displayProblem = displayNameProblem(operation.display_name);
  const descriptionIssue = descriptionProblem(operation.description);
  const tokens = scriptScope(
    body,
    stage,
    operationEventFields(),
    workflowIds,
    'program',
  );
  const rename = (next: string): string | null => {
    if (next === operation.name) return null;
    // The shape, the platform command names *and* the uniqueness within this stage, from the one
    // place that mirrors `validate.rs` (`invalid_operation` / `reserved_operation` /
    // `duplicate_operation`): `retry` and `abandon` are intercepted by the runtime before a
    // workflow operation of that name, so saving one would produce an operation publish refuses
    // and no client could ever send. The same judgement marks the stored value below, so a
    // duplicate the draft already carries is not only refused on rename.
    const problem = operationNameInStageProblem(stage, next);
    if (problem) return problem;
    mutate((value) => (value.name = next), { label: `${label} 名称` });
    return null;
  };

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>操作</h3>
        <DocField label="name">{operation.name}</DocField>
        <DocField label="显示名">
          {operation.display_name || '（未填写）'}
        </DocField>
        <DocField label="说明">{operation.description || '（空）'}</DocField>
        <DocField label="允许的角色">
          <DocChips values={operation.roles} empty="无角色" />
        </DocField>
        <DocField label="action" code>
          {operation.action.trim() === '' ? '（空）' : operation.action}
        </DocField>
      </section>
    );
  }

  return (
    <section className="inspector-section">
      <h3>操作</h3>
      <KeyInput
        key={`${stage.name}/${index}`}
        value={operation.name}
        label="名称（同一 stage 内唯一）"
        readOnly={false}
        field="operation-name"
        invalid={nameProblem}
        onCommit={rename}
      />
      {/* `display_name` and `description` are both required by publish
          (`validate.rs::validate_operation`, `invalid_display_name` / `invalid_description`), so
          each field carries the rule and says why it is red. The old hint ("建议填写显示名") told
          the author that a field which blocks publish was optional, and `invalid_description`
          had no `data-field` to be located at. */}
      <label className="field">
        显示名
        <input
          value={operation.display_name}
          data-field="operation-display"
          aria-invalid={displayProblem !== null || undefined}
          onChange={(event) =>
            mutate((value) => (value.display_name = event.target.value), {
              coalesce: true,
              label: `${label} 显示名`,
            })
          }
        />
        {displayProblem !== null && (
          <span className="error-text">{displayProblem}</span>
        )}
      </label>
      <label className="field">
        说明
        <textarea
          rows={3}
          value={operation.description}
          data-field="operation-description"
          aria-invalid={descriptionIssue !== null || undefined}
          onChange={(event) =>
            mutate((value) => (value.description = event.target.value), {
              coalesce: true,
              label: `${label} 说明`,
            })
          }
        />
        {descriptionIssue !== null && (
          <span className="error-text">{descriptionIssue}</span>
        )}
      </label>
      <div className="field-label">允许的角色（至少一个）</div>
      <div className="role-checks" data-field="operation-roles">
        {body.roles.length === 0 && (
          <span className="error-text">
            尚未声明角色。先在右侧「角色」面板添加角色，再勾选允许发送该操作的角色。
          </span>
        )}
        {body.roles.map((role) => {
          const checked = operation.roles.includes(role.name);
          const last = checked && operation.roles.length === 1;
          return (
            <label className="checkbox" key={role.name}>
              <input
                type="checkbox"
                checked={checked}
                disabled={last}
                title={
                  last
                    ? '至少保留一个角色；如需停用此操作，请删除操作。'
                    : checked
                      ? undefined
                      : '勾选后会同时加入该 stage 的 active roles。'
                }
                onChange={(event) =>
                  update(
                    (current) => {
                      let next = updateOperation(
                        current,
                        stage.name,
                        index,
                        (value) => {
                          if (event.target.checked) {
                            if (!value.roles.includes(role.name)) {
                              value.roles.push(role.name);
                            }
                          } else {
                            value.roles = value.roles.filter(
                              (item) => item !== role.name,
                            );
                          }
                        },
                      );
                      if (event.target.checked) {
                        next = updateStage(next, stage.name, (value) => {
                          if (!value.active_roles.includes(role.name)) {
                            value.active_roles.push(role.name);
                          }
                        });
                      }
                      return next;
                    },
                    { label: `${label} 允许的角色` },
                  )
                }
              />
              {role.name}
            </label>
          );
        })}
      </div>
      {body.roles.length > 0 && (
        <p className="hint">
          勾选角色即可授权；角色会同时加入该 stage 的 active roles。
        </p>
      )}
      {invalidRoles.length > 0 && (
        <div className="invalid-roles">
          <span className="hint">以下角色已不在 active roles 中：</span>
          {invalidRoles.map((role) => (
            <span className="invalid-role" key={role}>
              {role}
              <button
                type="button"
                className="icon"
                aria-label={`移除无效角色 ${role}`}
                onClick={() =>
                  mutate((value) => {
                    value.roles = value.roles.filter((item) => item !== role);
                  })
                }
              >
                ×
              </button>
            </span>
          ))}
        </div>
      )}
      {operation.roles.length === 0 && (
        <p className="error-text">操作至少需要一个角色，当前没有角色。</p>
      )}
      <ScriptInput
        label="action 脚本"
        rows={7}
        field="action"
        value={operation.action}
        tokens={tokens}
        hint="操作被发送时执行。可用 event.actor 获得发送者。"
        autoFocus={operation.name.startsWith('operation_') && operation.action === ''}
        onChange={(action) =>
          mutate((value) => (value.action = action), {
            coalesce: true,
            label: `${label} action`,
          })
        }
        readOnly={false}
      />
      <RowTools
        index={index}
        count={stage.operations.length}
        onMove={(delta) => {
          update(
            (current) =>
              updateStage(current, stage.name, (value) =>
                moveItem(value.operations, index, delta),
              ),
            { label: `移动${label}` },
          );
          onSelect(
            selectionAfterRowMove(
              'operation',
              stage.name,
              index,
              delta,
              stage.operations.length,
            ),
          );
        }}
        onDelete={() => {
          const next = selectionAfterRowDelete(
            'operation',
            stage.name,
            index,
            stage.operations.length,
          );
          update((current) =>
            updateStage(current, stage.name, (value) => {
              value.operations.splice(index, 1);
            }),
          );
          onSelect(next);
        }}
        deleteLabel="删除操作"
      />
    </section>
  );
}

function EventInspector({
  body,
  stage,
  index,
  event,
  update,
  readOnly,
  workflowIds,
  onSelect,
}: {
  body: WorkflowBody;
  stage: WorkflowStage;
  index: number;
  event: EventSpec;
  update: BodyUpdate;
  readOnly: boolean;
  workflowIds: string[];
  onSelect(selection: Selection | null): void;
}) {
  const mutate = (change: (value: EventSpec) => void, options?: EditOptions) =>
    update(
      (current) => updateEvent(current, stage.name, index, change),
      options,
    );
  const tokens = scriptScope(
    body,
    stage,
    eventFields(event),
    workflowIds,
    'program',
  );

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>事件</h3>
        <DocField label="event">{eventKindLabel(event.event)}</DocField>
        <DocField label="action" code>
          {event.action.trim() === '' ? '（空）' : event.action}
        </DocField>
      </section>
    );
  }

  return (
    <section className="inspector-section">
      <h3>事件</h3>
      <label className="field">
        event
        <select
          value={event.event}
          data-field="event-kind"
          onChange={(change) =>
            mutate(
              (value) =>
                (value.event = change.target.value as EventSpec['event']),
              { label: `事件 ${stage.name}/${index + 1} 类型` },
            )
          }
        >
          {EVENT_KINDS.map((kind) => {
            const used = stage.events.some(
              (item, itemIndex) => itemIndex !== index && item.event === kind,
            );
            return (
              <option key={kind} value={kind} disabled={used}>
                {eventKindLabel(kind)}
                {used ? '（已被使用）' : ''}
              </option>
            );
          })}
        </select>
      </label>
      <ScriptInput
        label="action 脚本"
        rows={7}
        field="action"
        value={event.action}
        tokens={tokens}
        hint={eventFields(event).length > 0 ? `本事件可用：${eventFields(event).join('、')}` : '本事件没有额外字段。'}
        autoFocus={event.action === ''}
        onChange={(action) =>
          mutate((value) => (value.action = action), {
            coalesce: true,
            label: `事件 ${stage.name}/${index + 1} action`,
          })
        }
        readOnly={false}
      />
      <RowTools
        index={index}
        count={stage.events.length}
        onMove={(delta) => {
          update(
            (current) =>
              updateStage(current, stage.name, (value) =>
                moveItem(value.events, index, delta),
              ),
          );
          onSelect(
            selectionAfterRowMove(
              'event',
              stage.name,
              index,
              delta,
              stage.events.length,
            ),
          );
        }}
        onDelete={() => {
          const next = selectionAfterRowDelete(
            'event',
            stage.name,
            index,
            stage.events.length,
          );
          update((current) =>
            updateStage(current, stage.name, (value) => {
              value.events.splice(index, 1);
            }),
          );
          onSelect(next);
        }}
        deleteLabel="删除事件"
      />
      <p className="hint">
        每个 stage 每种事件最多一个。事件没有角色限制；在 action 中判断
        event 字段决定是否处理。
      </p>
    </section>
  );
}

function CreatedInspector({
  body,
  stage,
  index,
  effect,
  update,
  readOnly,
  workflowIds,
  validation,
  onSelect,
}: {
  body: WorkflowBody;
  stage: WorkflowStage;
  index: number;
  effect: CreatedEffect;
  update: BodyUpdate;
  readOnly: boolean;
  workflowIds: string[];
  validation: Validation | null;
  onSelect(selection: Selection | null): void;
}) {
  const kind = effectKind(effect);
  // `validate.rs` names two fields of a `create_child` effect: the workflow id at
  // `.create_child.workflow` (`invalid_workflow_id` / `unknown_child_workflow`) and each count
  // segment at `.create_child.title.segments[k]` (`invalid_workflow_id` / `unknown_workflow`).
  // Both are values a draft saves as they are - only publish refuses them - so neither field
  // said anything while the error sat in the validation panel. Each reason is kept next to the
  // id it names (`reasonFor`), so it disappears as soon as the author changes that id.
  const prefix = `stages[${stageIndex(body, stage.name)}].created[${index}].create_child`;
  const reasons = new Map<number, ValidationIssue>();
  let workflowIssue: ValidationIssue | null = null;
  // The template's own rules (`empty_title` / `title_too_long`) are reported at the template,
  // not at a segment, because the author edits it as one string.
  let titleReason: string | null = null;
  for (const issue of validation?.errors ?? []) {
    if (issue.path === `${prefix}.workflow`) workflowIssue = issue;
    if (issue.path === `${prefix}.title`) titleReason = issue.message;
    const segment = /^\.title\.segments\[(\d+)\]$/.exec(
      issue.path.slice(prefix.length),
    );
    if (segment) reasons.set(Number(segment[1]), issue);
  }
  // Which field an issue is about is decided by `path`; `code` says which rule. The rule is
  // then re-checked against the current value, so a reason from the previous validation round
  // does not stay under an id the author has already corrected - and nothing here reads the
  // server's message text, which used to make the warning depend on `{:?}` formatting.
  const workflowProblem = (workflow: string): string | null => {
    if (workflowIssue === null) return null;
    switch (workflowIssue.code) {
      case 'invalid_workflow_id':
        return isKey(workflow) ? null : workflowIssue.message;
      case 'unknown_child_workflow':
        return isKey(workflow) && !workflowIds.includes(workflow)
          ? workflowIssue.message
          : null;
      default:
        return null;
    }
  };
  const set = (next: CreatedEffect, options?: EditOptions) =>
    update(
      (current) =>
        updateStage(current, stage.name, (value) => {
          value.created[index] = next;
        }),
      options,
    );

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>进入效果</h3>
        <DocField label="类型">
          {kind === 'set_state' ? 'set_state' : 'create_child'}
        </DocField>
        {kind === 'set_state' && 'set_state' in effect && (
          <DocField label="状态">{taskStateLabel(effect.set_state)}</DocField>
        )}
        {kind === 'create_child' && 'create_child' in effect && (
          <>
            <DocField label="子流程">{effect.create_child.workflow}</DocField>
            <DocField label="标题模板" code>
              {effect.create_child.title}
            </DocField>
          </>
        )}
      </section>
    );
  }

  return (
    <section className="inspector-section">
      <h3>进入效果</h3>
      <label className="field">
        类型
        <select
          value={kind}
          onChange={(event) => {
            if (event.target.value === 'set_state') {
              set({ set_state: 'in_progress' }, { label: '切换进入效果类型' });
            } else {
              set(
                {
                  create_child: {
                    workflow: workflowIds[0] ?? '',
                    title: '子 Task',
                  },
                },
                { label: '切换进入效果类型' },
              );
            }
          }}
        >
          <option value="set_state">设置状态（set_state）</option>
          <option value="create_child">创建子 Task（create_child）</option>
        </select>
      </label>
      {kind === 'set_state' && 'set_state' in effect && (
        <label className="field">
          状态
          <select
            value={effect.set_state}
            data-field="created-state"
            onChange={(event) =>
              set(
                { set_state: event.target.value as SetState },
                { label: '修改进入效果状态' },
              )
            }
          >
            {/* A draft can carry a state this editor does not know (written through the API
                or the CLI, or a value a later version adds). Keeping it as an option means
                editing this row cannot silently rewrite it to a state the definition never
                had - the select shows what the definition says. */}
            {(SET_STATES.includes(effect.set_state)
              ? SET_STATES
              : [...SET_STATES, effect.set_state]
            ).map((state) => (
              <option key={state} value={state}>
                {taskStateLabel(state)}
              </option>
            ))}
          </select>
        </label>
      )}
      {kind === 'create_child' && 'create_child' in effect && (
        <div className="stack">
          <label className="field">
            子流程
            <input
              value={effect.create_child.workflow}
              list="workflow-ids"
              data-field="created-workflow"
              aria-invalid={workflowProblem(effect.create_child.workflow) !== null || undefined}
              onChange={(event) =>
                set(
                  {
                    create_child: {
                      ...effect.create_child,
                      workflow: event.target.value,
                    },
                  },
                  {
                    coalesce: true,
                    label: '修改进入效果子流程',
                  },
                )
              }
            />
            {workflowProblem(effect.create_child.workflow) !== null && (
              <span className="error-text">
                {workflowProblem(effect.create_child.workflow)}
              </span>
            )}
          </label>
          <div className="field">
            <span className="field-label">标题模板</span>
            <TitleEditor
              value={effect.create_child.title}
              workflowIds={workflowIds}
              issues={reasons}
              problem={titleReason}
              onChange={(title) =>
                set(
                  { create_child: { ...effect.create_child, title } },
                  { coalesce: true, label: '修改标题模板' },
                )
              }
            />
          </div>
        </div>
      )}
      <RowTools
        index={index}
        count={stage.created.length}
        onMove={(delta) => {
          update((current) =>
            updateStage(current, stage.name, (value) =>
              moveItem(value.created, index, delta),
            ),
          );
          onSelect(
            selectionAfterRowMove(
              'created',
              stage.name,
              index,
              delta,
              stage.created.length,
            ),
          );
        }}
        onDelete={() => {
          const next = selectionAfterRowDelete(
            'created',
            stage.name,
            index,
            stage.created.length,
          );
          update((current) =>
            updateStage(current, stage.name, (value) => {
              value.created.splice(index, 1);
            }),
          );
          onSelect(next);
        }}
        deleteLabel="删除进入效果"
      />
      <p className="hint">每次进入 stage 按顺序执行；自转移也会重新执行。</p>
    </section>
  );
}

function ApprovalBanner({
  pattern,
  stage,
  onSelect,
  onFocusField,
}: {
  pattern: ApprovalPattern;
  stage: WorkflowStage;
  onSelect(selection: Selection | null): void;
  onFocusField?(field: string, stage?: string): void;
}) {
  return (
    <div className="template-banner">
      <strong>全员确认模板</strong>
      <span>
        所有 {pattern.role} 确认后 →{' '}
        {pattern.target === ENDED_STAGE ? '结束' : pattern.target}
      </span>
      <div className="template-links">
        <button
          type="button"
          className="link"
          onClick={() => {
            const index = stage.operations.findIndex(
              (item) => item.name === pattern.operation,
            );
            if (index >= 0) {
              onSelect({ kind: 'operation', stage: stage.name, index });
            }
          }}
        >
          查看 operation
        </button>
        <button
          type="button"
          className="link"
          onClick={() => onFocusField?.(`var:${pattern.variable}`, stage.name)}
        >
          查看变量 {pattern.variable}
        </button>
      </div>
    </div>
  );
}

function TransitionInspector({
  body,
  stage,
  index,
  transition,
  update,
  readOnly,
  workflowIds,
  onSelect,
  onFocusField,
}: {
  body: WorkflowBody;
  stage: WorkflowStage;
  index: number;
  transition: TransitionSpec;
  update: BodyUpdate;
  readOnly: boolean;
  workflowIds: string[];
  onSelect(selection: Selection | null): void;
  onFocusField?(field: string, stage?: string): void;
}) {
  // One entry per name, like the canvas, the edges and the stage nav (`declaredStages`): a
  // duplicate declaration rendered two `<option key="review">` with the same `value` - one choice
  // shown twice, and two children with the same key.
  const stages = declaredStages(body).map((item) => item.name);
  const targets = [...stages, ENDED_STAGE];
  const mutate = (
    change: (value: TransitionSpec) => void,
    options?: EditOptions,
  ) =>
    update(
      (current) => updateTransition(current, stage.name, index, change),
      options,
    );
  const pattern = approvalPattern(stage, transition);
  // `on` is an expression, so it gets neither `create_issue` nor a statement skeleton.
  const onTokens = scriptScope(body, stage, [], workflowIds, 'expression');
  const actionTokens = scriptScope(body, stage, [], workflowIds, 'program');
  const parallel = stage.transitions.filter(
    (item) => item.to === transition.to,
  ).length;
  const label = `转移 ${stage.name}/${index + 1}`;

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>转移</h3>
        {pattern && (
          <ApprovalBanner
            pattern={pattern}
            stage={stage}
            onSelect={onSelect}
            onFocusField={onFocusField}
          />
        )}
        <DocField label="on" code>
          {transition.on}
        </DocField>
        <DocField label="action" code>
          {transition.action.trim() === '' ? '（空）' : transition.action}
        </DocField>
        <DocField label="to">
          {transition.to === ENDED_STAGE ? '结束（ended）' : transition.to}
        </DocField>
      </section>
    );
  }

  return (
    <section className="inspector-section">
      <h3>转移</h3>
      {pattern && (
        <ApprovalBanner
          pattern={pattern}
          stage={stage}
          onSelect={onSelect}
          onFocusField={onFocusField}
        />
      )}
      <ScriptInput
        label="on 表达式（为 true 时转移）"
        rows={4}
        field="on"
        value={transition.on}
        tokens={onTokens}
        hint="必须是返回 boolean 的表达式；on 中不能使用任何 event.* 字段，也不能写 create_issue 这类语句（只在 action 里可用）。"
        autoFocus={transition.on === 'false'}
        onChange={(on) =>
          mutate((value) => (value.on = on), {
            coalesce: true,
            label: `${label} on`,
          })
        }
        readOnly={false}
      />
      <ScriptInput
        label="action 脚本（可选，on 匹配后、进入 to 前执行）"
        rows={4}
        field="transition-action"
        value={transition.action}
        tokens={actionTokens}
        hint="同样不能使用 event.*。目标是 ended 时可在这里写入 result。"
        onChange={(action) =>
          mutate((value) => (value.action = action), {
            coalesce: true,
            label: `${label} action`,
          })
        }
        readOnly={false}
      />
      <label className="field">
        to
        <select
          value={transition.to}
          data-field="to"
          onChange={(event) =>
            mutate((value) => (value.to = event.target.value), {
              label: `${label} 目标`,
            })
          }
        >
          {!targets.includes(transition.to) && (
            <option value={transition.to}>{transition.to}（不存在）</option>
          )}
          {stages.map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
          <option value={ENDED_STAGE}>结束（ended）</option>
        </select>
      </label>
      {transition.to === ENDED_STAGE && (
        <p className="hint">
          如需返回结果，在 action 中写入 result；非空 result 会复制到 task.result。
        </p>
      )}
      {transition.to === stage.name && (
        <p className="hint">
          自转移会重新进入当前 stage：stage 变量重置，进入效果重新执行。
        </p>
      )}
      {parallel > 1 && (
        <p className="hint">
          本 stage 到 {transition.to === ENDED_STAGE ? '结束' : transition.to}{' '}
          共 {parallel} 条转移，按顺序求值，第一条 on 为 true 的执行。
        </p>
      )}
      <RowTools
        index={index}
        count={stage.transitions.length}
        onMove={(delta) => {
          update(
            (current) =>
              updateStage(current, stage.name, (value) =>
                moveItem(value.transitions, index, delta),
              ),
            { label: `移动${label}` },
          );
          onSelect(
            selectionAfterRowMove(
              'transition',
              stage.name,
              index,
              delta,
              stage.transitions.length,
            ),
          );
        }}
        onDelete={() => {
          const next = selectionAfterRowDelete(
            'transition',
            stage.name,
            index,
            stage.transitions.length,
          );
          update((current) =>
            updateStage(current, stage.name, (value) => {
              value.transitions.splice(index, 1);
            }),
          );
          onSelect(next);
        }}
        deleteLabel="删除转移"
      />
    </section>
  );
}

/**
 * Base values for the two options of a stage reference select that no declared stage stands for:
 * "未设置" (`UNSET_TARGET`) and the option that keeps an empty / whitespace-only target visible
 * (`BLANK_TARGET`).
 *
 * Neither can be the literal `""`: the select needs `""` for "未设置", so a carried `""` would
 * render as "未设置" (`value=""` matches that option) — the AST keeps `Some("")`,
 * `unknown_reject_stage` / `unknown_retry_stage` point at it, and the current value could not be
 * cleared in one step (choosing "未设置" would be a no-op when the select's value already is `''`).
 *
 * They are only bases: neither may be a fixed string, because `PUT .../draft` checks nothing but
 * the structure and a stage name is judged only at publish, so any name - `""` or `__blank__`
 * included - can be one of the candidates. A fixed value would then share one option `value` with
 * that candidate: choosing the stage would be read as clearing the field (the author's target
 * silently replaced by "未设置"), and a carried `""` could not be told apart from a stage named
 * like the sentinel. `stageTargetOptionValues` derives both from the candidates at hand, so every
 * candidate writes its own name into `reject_to` / `retry_to` and only "未设置" clears the field.
 */
const UNSET_TARGET = '__unset__';
const BLANK_TARGET = '__blank__';

/**
 * The option values "未设置" and the carried-blank option get for the candidates `taken`.
 *
 * Both are chosen so they are not in `taken` and not equal to each other; the empty target is only
 * ever produced by the "未设置" option, never by a stage that happens to be named like a sentinel.
 */
function stageTargetOptionValues(taken: readonly string[]): { unset: string; blank: string } {
  const names = new Set(taken);
  const unused = (base: string): string => {
    let value = base;
    while (names.has(value)) value = `${value}_`;
    return value;
  };
  const unset = unused(UNSET_TARGET);
  names.add(unset);
  return { unset, blank: unused(BLANK_TARGET) };
}

/**
 * A stage reference field (`reject_to` / `retry_to`).
 *
 * The options are "未设置" plus every declared stage - the stage itself included, because a
 * self reference is a real design here: `reject_to` on its own stage is legal (`reject`
 * re-enters it) and `retry_to` on its own stage re-enters it too, running the entry effects
 * again (stage variables reset, `created` replayed) - something "未设置" cannot express, since
 * the default `retry` only resets the stage variables of the stage it resumes in. The `to`
 * select of a transition lists the current stage for the same reason. Filtering it out left
 * the write path unable to create a value the read path explains, and a draft that carried one
 * (written through the API / the CLI) could not get it back once cleared.
 *
 * The definition's own value also stays visible when it is not a declared stage: a target that
 * was renamed or deleted (`unknown_reject_stage` / `unknown_retry_stage`), or an empty /
 * whitespace-only string written through the API or the CLI (that one would otherwise render
 * as "未设置"). Rendering it as "未设置" made the publish error point at a field that looked
 * empty while its real target could not be read - or cleared in one step. Same idea as the
 * `set_state` select keeping a state the editor does not know.
 */
function StageTargetField({
  label,
  hint,
  unknownCode,
  value,
  currentStage,
  stageNames,
  onChange,
}: {
  label: 'reject_to' | 'retry_to';
  hint: string;
  unknownCode: string;
  value: string | null | undefined;
  currentStage: string;
  stageNames: string[];
  onChange(target: string | undefined): void;
}) {
  const carried = value ?? undefined;
  const blank = carried !== undefined && carried.trim() === '';
  const current = blank ? undefined : carried;
  const options =
    current === undefined || stageNames.includes(current)
      ? stageNames
      : [...stageNames, current];
  const selfTarget = current !== undefined && current === currentStage;
  const undeclared = current !== undefined && !stageNames.includes(current);
  const { unset, blank: blankOption } = stageTargetOptionValues(options);
  return (
    <>
      <label className="field">
        {label}
        <select
          value={blank ? blankOption : (current ?? unset)}
          data-field={label}
          onChange={(event) => {
            const next = event.target.value;
            onChange(next === unset || next === blankOption ? undefined : next);
          }}
        >
          <option value={unset}>未设置</option>
          {blank && (
            <option value={blankOption}>{`${JSON.stringify(carried)}（空字符串或纯空白）`}</option>
          )}
          {options.map((name) => (
            <option key={name} value={name}>
              {name}
              {name !== currentStage
                ? stageNames.includes(name)
                  ? ''
                  : '（未声明的 stage）'
                : label === 'retry_to'
                  ? '（本 stage：retry 原地重入）'
                  : '（本 stage：reject 原地重入）'}
            </option>
          ))}
        </select>
      </label>
      <p className="hint">{hint}</p>
      {blank && (
        <p className="hint">
          当前值是 {JSON.stringify(carried)}（空字符串或纯空白）: 它不是已声明的 stage，发布校验会以 {unknownCode} 定位它，运行时会拿这个空名去进入
          stage。选中新的目标或「未设置」即可清除。
        </p>
      )}
      {(selfTarget || undeclared) && (
        <p className="hint">
          当前值 {current}
          {selfTarget
            ? label === 'retry_to'
              ? ' 是本 stage，retry 会原地重入（stage 变量重置、进入效果重新执行）；本 stage 是失败 stage 时发布校验以 retry_to_failure_stage 拒绝它。'
              : ' 是本 stage，reject 会原地重入本 stage（这是合法的）。'
            : ` 不是已声明的 stage（可能已删除或改名），发布校验会以 ${unknownCode} 定位它。`}
          选中新的目标或「未设置」即可清除。
        </p>
      )}
    </>
  );
}

/**
 * Read-only counterpart of `StageTargetField`: a reference the options cannot express (a target
 * that is no longer declared, or an empty / whitespace-only string) still has to show the value
 * the AST carries - `target ?? '未设置'` rendered `""` as nothing at all.
 */
function stageTargetDisplay(target: string | null | undefined): string {
  if (target === undefined || target === null) return '未设置';
  if (target.trim() === '') {
    return `${JSON.stringify(target)}（空字符串或纯空白，不是已声明的 stage）`;
  }
  return target;
}

/**
 * The references that keep a stage or a role from being deleted (`model.ts`'s
 * `stageIncomingReferences` / `roleReferenceTargets`).
 *
 * A `field` item opens the object that holds the reference. A `declaration` item is a field of a
 * copy of a stage name - the rows of a copy exist nowhere a `Selection` can point at, and opening
 * the addressed declaration of that name would open a different object under this label - so it
 * is a warning that names the copy and the panel that clears it (`removeStageCopies`, the
 * "同名声明 ×N" notice) instead of a link. The item still blocks the delete: the copy becomes the
 * declaration the name addresses as soon as the addressed one is renamed or deleted, and then the
 * reference is live.
 */
function ReferenceList({
  hint,
  references,
  onSelect,
}: {
  hint: string;
  references: ReferenceTarget[];
  onSelect(selection: Selection | null): void;
}) {
  if (references.length === 0) return null;
  return (
    <div className="reference-list">
      <span className="hint">{hint}</span>
      {references.map((reference) =>
        reference.kind === 'field' ? (
          <button
            type="button"
            className="link"
            key={JSON.stringify(reference)}
            onClick={() => onSelect(reference.selection)}
          >
            {reference.label}
          </button>
        ) : (
          <span className="hint" key={JSON.stringify(reference)}>
            {reference.label}（在 stage {reference.stage} 的「同名声明」里清除）
          </span>
        ),
      )}
    </div>
  );
}

/**
 * One row of a copy's reference list: what the reference keeps from being deleted, then the copy's
 * field that holds it (`model.ts::stageCopySummary`).
 *
 * The label alone does not identify the row - a copy's `active_roles` entries are all worded
 * `review 的第 2 份同名声明的 active_roles`, whatever role they name, and a transition says
 * `转移 1` without naming the stage it enters - so the blocked stage / role is printed in front of
 * it and the author can tell which delete this repair clears.
 */
function copyReferenceRow(reference: StageCopyReference): string {
  const { blocked } = reference;
  const blockedBy =
    blocked.kind === 'stage'
      ? `阻止删除 stage ${blocked.name}`
      : `阻止删除角色 ${blocked.name}`;
  return `${blockedBy}：${reference.label}`;
}

function StageInspector({
  body,
  stage,
  readOnly,
  workflowIds,
  onChange,
  onSelect,
  onFocusField,
  onStageRenamed,
}: {
  body: WorkflowBody;
  stage: WorkflowStage;
  readOnly: boolean;
  workflowIds: string[];
  onChange: BodyUpdate;
  onSelect(selection: Selection | null): void;
  onFocusField?(field: string, stage?: string): void;
  onStageRenamed?(from: string, to: string): void;
}) {
  const [approvalOpen, setApprovalOpen] = useState(false);
  const [approvalRole, setApprovalRole] = useState(
    stage.active_roles[0] ?? '',
  );
  const [approvalOperation, setApprovalOperation] = useState('review_approved');
  const [approvalTarget, setApprovalTarget] = useState(ENDED_STAGE);
  const [approvalError, setApprovalError] = useState<string | null>(null);
  // The template form writes `operation.name` straight into the AST, so it is held to the same
  // rule as the rename path (`operationNameProblem`) - otherwise the form could produce an
  // operation publish refuses (`invalid_operation` / `reserved_operation`) with nothing marking
  // the field. An empty name keeps the documented default.
  const approvalOperationName =
    approvalOperation.trim() === '' ? 'review_approved' : approvalOperation.trim();
  const approvalOperationProblem = operationNameProblem(approvalOperationName);
  // The panel lets an active role be removed while the form is open, so a role that is gone is no
  // longer a choice: the select falls back to the first remaining role instead of rendering blank
  // (the value is not among the options) and letting 生成 fail on a value that no longer exists.
  const approvalRoleValue = stage.active_roles.includes(approvalRole)
    ? approvalRole
    : (stage.active_roles[0] ?? '');
  // Same rule for the target, which the panel cannot keep alive either: undoing a stage rename
  // while the form is open puts the old name back, so `approvalTarget` can name a stage the
  // select no longer offers (a controlled select then renders blank) and the generated
  // transition would point at a stage nobody declared (`unknown_transition_stage`, and
  // `deriveEdges` draws no edge for it). Fall back to `ended`, which is always a valid target;
  // `applyApprovalTemplate` refuses an undeclared target for every other caller.
  const approvalTargetValue =
    approvalTarget === ENDED_STAGE || findStage(body, approvalTarget)
      ? approvalTarget
      : ENDED_STAGE;
  // Every field of the form and its refusal are one piece of state for one form session. Opening
  // the form starts from §12.8's defaults, so a name the form refused (`批准`, `retry`) and the
  // failure of an earlier attempt are not shown under a form that has just been opened - the
  // error would describe inputs that no longer exist.
  const resetApprovalForm = () => {
    setApprovalRole(stage.active_roles[0] ?? '');
    setApprovalOperation('review_approved');
    setApprovalTarget(ENDED_STAGE);
    setApprovalError(null);
  };

  const isInitial = body.initial_stage === stage.name;
  const incoming = stageIncomingReferences(body, stage.name);
  // A draft written through the API / CLI can already carry a name publish refuses
  // (`invalid_stage_name` / `reserved_stage_name` / `duplicate_stage_name`); the field has to
  // show that, not only a rejected rename - the validation panel focuses `stage-name` but the
  // input used to look perfectly normal. Same rule as `OperationInspector`'s name.
  const nameProblem = stageNameProblem(body, stage.name, stage.name);
  // A draft can declare the same stage name more than once (`duplicate_stage_name`; `PUT
  // .../draft` only checks the structure). A name is not a unique key - canvas positions, the
  // layout and `Selection` all address a stage by it - so `model.ts::stageIndex` resolves the
  // ambiguity once, to the first declaration: this panel, every write path and the canvas act on
  // that copy only, and the copies nothing addresses are listed here with a way to clear them.
  // Without that, every stage-level edit landed in both copies and the only repair (renaming one
  // of them) renamed both.
  //
  // Clearing them is a destructive edit of rows nothing displays: this notice is also the repair
  // path a delete guard points at when a copy holds the reference (`kind: 'declaration'` item of
  // `stageIncomingReferences` / `roleReferenceTargets`), so it lists what each copy carries and
  // which blocked delete the removal clears - and the confirmation repeats that list instead of
  // only counting declarations (`model.ts::stageCopySummary`).
  //
  // Only a name declared more than once has copies to list. `stageCopySummary` reads every field
  // of the copies and words the guard items they hold, and this panel re-renders on every edit
  // (active roles, variable types, undo / redo, a validation refresh), so it runs only in that
  // state - a single declaration paid the whole enumeration on the render path for a notice it
  // never shows, and so did the read-only branch below, which returns before this list is used.
  const copyCount = stageCopies(body, stage.name);
  const duplicateCopies = copyCount - 1;
  const copies = duplicateCopies > 0 ? stageCopySummary(body, stage.name) : null;
  const copyContents = copies?.contents ?? [];
  const copyReferences = copies?.references ?? [];
  const rename = (next: string): string | null => {
    if (next === stage.name) return null;
    const problem = stageNameProblem(body, next, stage.name);
    if (problem) return problem;
    onChange((current) => renameStage(current, stage.name, next), {
      label: `重命名 stage ${stage.name}`,
    });
    onStageRenamed?.(stage.name, next);
    onSelect({ kind: 'stage', stage: next });
    return null;
  };

  const setActiveRoles = (change: (roles: string[]) => string[]) =>
    onChange(
      (current) =>
        updateStage(current, stage.name, (value) => {
          value.active_roles = change(value.active_roles);
        }),
      { label: `修改 ${stage.name} active roles` },
    );
  // `validate.rs` refuses these (`unknown_role` / `duplicate_active_role`), and the checkbox list
  // above cannot show either: it iterates `body.roles`, so a name nothing declares has no row at
  // all, and a name listed twice renders as one checked box. The list is one entry per name
  // (`model.ts::activeRoleProblems`) - the validator reports per occurrence and a name can be both
  // unknown and repeated, but a field has one removal per name, so two chips for `["ghost",
  // "ghost"]` (same React key, same label, same effect) would only duplicate the entry point.
  const roleProblems = activeRoleProblems(stage, body.roles);
  // The candidate lists of the stage's own reference fields (`reject_to`, `retry_to`, the
  // template target) hold one entry per name, the same projection as the canvas, the edges, the
  // stage nav and the transition's `to`. Enumerating `body.stages` offered a draft that declares
  // one name twice two identical options (same `value`, same React key) - including two copies of
  // the "（本 stage：…）" suffix, so nothing told the author which one was the declaration the
  // panel edits.
  const declaredStageNames = declaredStages(body).map((item) => item.name);
  // `active_roles` may list a name twice (`duplicate_active_role`), and the template form
  // generates from a name: one option per name (`model.ts::activeRoleNames`).
  const approvalRoles = activeRoleNames(stage);

  const addEffect = (effect: CreatedEffect) => {
    const index = stage.created.length;
    onChange(
      (current) => addCreated(current, stage.name, effect)[0],
      { label: '添加进入效果' },
    );
    onSelect({ kind: 'created', stage: stage.name, index });
    onFocusField?.(
      'set_state' in effect ? 'created-state' : 'created-workflow',
      stage.name,
    );
  };

  const unusedEvent = EVENT_KINDS.find(
    (kind) => !stage.events.some((event) => event.event === kind),
  );
  const addEventHandler = () => {
    if (unusedEvent === undefined) return;
    const index = stage.events.length;
    onChange(
      (current) => addEvent(current, stage.name, { event: unusedEvent, action: '' })[0],
      { label: '添加事件' },
    );
    onSelect({ kind: 'event', stage: stage.name, index });
    onFocusField?.('action', stage.name);
  };

  const applyApproval = () => {
    try {
      const result = applyApprovalTemplate(body, stage.name, {
        role: approvalRoleValue,
        operation: approvalOperation,
        target: approvalTargetValue,
      });
      if (!result) throw new Error('stage 已不存在。');
      onChange(() => result.body, { label: '添加全员确认模板' });
      setApprovalOpen(false);
      setApprovalError(null);
      onSelect({
        kind: 'transition',
        stage: stage.name,
        index: result.transition,
      });
      onFocusField?.('on', stage.name);
    } catch (failure) {
      setApprovalError(
        failure instanceof Error ? failure.message : String(failure),
      );
    }
  };

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>Stage</h3>
        <DocField label="name">{stage.name}</DocField>
        <DocField label="初始 stage">{isInitial ? '是' : '否'}</DocField>
        <DocField label="reject_to">{stageTargetDisplay(stage.reject_to)}</DocField>
        <DocField label="retry_to">{stageTargetDisplay(stage.retry_to)}</DocField>
        <DocField label="active roles">
          <DocChips values={stage.active_roles} empty="无角色" />
        </DocField>
        <DocField label="stage 变量">
          <VariablesEditor
            vars={stage.vars}
            readOnly
            emptyHint="尚未声明变量"
            onChange={() => {}}
          />
        </DocField>
        <DocField label="事件">
          {stage.events.length === 0 ? (
            <span className="hint">无</span>
          ) : (
            <ul className="plain-list">
              {stage.events.map((event, index) => (
                <li key={index}>
                  {eventKindLabel(event.event)}：{compactScript(event.action)}
                </li>
              ))}
            </ul>
          )}
        </DocField>
        <DocField label="进入效果">
          {stage.created.length === 0 ? (
            <span className="hint">无</span>
          ) : (
            <ul className="plain-list">
              {stage.created.map((effect, index) => (
                <li key={index}>{effectDisplayLabel(effect)}</li>
              ))}
            </ul>
          )}
        </DocField>
        <DocField label="转移">
          {stage.transitions.length === 0 ? (
            <span className="hint">无</span>
          ) : (
            <ul className="plain-list">
              {stage.transitions.map((transition, index) => (
                <li key={index}>
                  → {transition.to === ENDED_STAGE ? '结束' : transition.to}：
                  on {transition.on}
                </li>
              ))}
            </ul>
          )}
        </DocField>
      </section>
    );
  }

  // Only task variables are off limits here: a stage variable may share a name with a
  // variable of another stage (`validate.rs` refuses a stage variable that shadows a *task*
  // variable, and RFC 0006 §3.1 says the same). Adding every other stage's names made the
  // panel reject a name the publish check accepts - two review stages could not each have
  // their own `approved` - while no validation rule needs that uniqueness.
  const stageVarsExisting = Object.keys(body.vars);

  return (
    <section className="inspector-section">
      <h3>Stage</h3>
      <KeyInput
        key={stage.name}
        value={stage.name}
        label="name"
        readOnly={false}
        field="stage-name"
        invalid={nameProblem}
        onCommit={rename}
      />
      {duplicateCopies > 0 && (
        // The repair path for `duplicate_stage_name`. The canvas, the layout and this panel all
        // address the first declaration, so a second copy is content nobody can reach; the delete
        // button below removes one declaration at a time, so it is not a way to clear them either.
        // Renaming the addressed stage is enough to make the name unique again (the copies keep
        // the old one); this clears them instead. A validation item that points into a copy
        // (`Editor.locate`) lands here, because the field it names is not editable anywhere:
        // the group is the focus target (`tabIndex={-1}`, not in the tab order).
        <div
          className="invalid-roles"
          data-field="stage-copies"
          tabIndex={-1}
          role="group"
          aria-label="同名 stage 声明"
        >
          <span className="invalid-role">
            同名声明 ×{copyCount}
            <button
              type="button"
              className="icon"
              title="只保留面板编辑的这一份，删除其余同名 stage"
              aria-label="删除多余的同名 stage"
              onClick={() => {
                // The confirmation lists what each extra declaration carries and which blocked
                // delete removing it clears: this is the only place those rows are shown, and the
                // guard makes the author come here to remove a reference.
                const detail = [
                  `stage ${stage.name} 在草稿里声明了 ${copyCount} 份。只保留这一份并删除其余 ${duplicateCopies} 份？`,
                  ...(copyContents.length > 0
                    ? ['将一起删除：', ...copyContents]
                    : []),
                  ...(copyReferences.length > 0
                    ? [
                        `其中 ${copyReferences.length} 处引用正阻止其他 stage / 角色被删除：`,
                        ...copyReferences.map(copyReferenceRow),
                      ]
                    : []),
                ].join('\n');
                if (!window.confirm(detail)) return;
                onChange((current) => removeStageCopies(current, stage.name), {
                  label: `删除多余的同名 stage ${stage.name}`,
                });
              }}
            >
              ×
            </button>
          </span>
          <span className="hint">
            面板、画布和布局都按 name 定位 stage，只作用于第一份；其余{' '}
            {duplicateCopies} 份不可编辑，发布也会被 duplicate_stage_name 拒绝。
          </span>
          {copyContents.length > 0 && (
            <span className="hint">
              删除它们会一起丢掉：{copyContents.join('；')}。
            </span>
          )}
          {copyReferences.length > 0 && (
            <span className="hint">
              其中 {copyReferences.length} 处引用正阻止其他 stage / 角色被删除：
              {copyReferences.map(copyReferenceRow).join('；')}。
            </span>
          )}
        </div>
      )}
      <label className="checkbox">
        <input
          type="checkbox"
          checked={isInitial}
          data-field="initial"
          onChange={(event) =>
            onChange(
              (current) => ({
                ...current,
                initial_stage: event.target.checked ? stage.name : null,
              }),
              { label: '设置初始 stage' },
            )
          }
        />
        初始 stage
      </label>
      {/*
        `reject_to` / `retry_to` are hard references: `validate.rs` refuses to
        publish a body whose target is not a declared stage, `stageIncomingReferences`
        keeps a stage from being deleted while another stage targets it, and the
        runtime enters the target on reject/retry. They were only shown in the
        read-only view, so a draft that carried one (a copied platform workflow
        does) had no way to see or clear it, and a publish error about an unknown
        target could not be fixed from this panel.
      */}
      <StageTargetField
        label="reject_to"
        hint="收到 reject 操作时进入的 stage；不设置时回到初始 stage。"
        unknownCode="unknown_reject_stage"
        value={stage.reject_to}
        currentStage={stage.name}
        stageNames={declaredStageNames}
        onChange={(target) =>
          onChange(
            (current) =>
              updateStage(current, stage.name, (value) => {
                value.reject_to = target;
              }),
            { label: `修改 ${stage.name} reject_to` },
          )
        }
      />
      <StageTargetField
        label="retry_to"
        hint="failed 任务被 retry 时进入的 stage；不设置时留在原 stage 恢复（stage 变量重置后求值一次）。"
        unknownCode="unknown_retry_stage"
        value={stage.retry_to}
        currentStage={stage.name}
        stageNames={declaredStageNames}
        onChange={(target) =>
          onChange(
            (current) =>
              updateStage(current, stage.name, (value) => {
                value.retry_to = target;
              }),
            { label: `修改 ${stage.name} retry_to` },
          )
        }
      />
      <div className="field-label">active roles</div>
      <div className="role-checks">
        {body.roles.length === 0 && (
          <span className="hint">
            尚未声明角色。{' '}
            <button
              type="button"
              className="link"
              onClick={() =>
                document
                  .querySelector<HTMLInputElement>('#new-role-name')
                  ?.focus()
              }
            >
              去添加角色
            </button>
          </span>
        )}
        {body.roles.map((role) => (
          <label className="checkbox" key={role.name}>
            <input
              type="checkbox"
              checked={stage.active_roles.includes(role.name)}
              onChange={(event) => {
                const referenced = stage.operations.filter((operation) =>
                  operation.roles.includes(role.name),
                ).length;
                if (
                  !event.target.checked &&
                  referenced > 0 &&
                  !window.confirm(
                    `「${role.name}」仍被 ${referenced} 个操作引用。移除后这些操作会保留该角色并显示为无效角色，校验会报错。确定移除？`,
                  )
                ) {
                  return;
                }
                setActiveRoles((roles) =>
                  event.target.checked
                    ? roles.includes(role.name)
                      ? roles
                      : [...roles, role.name]
                    : roles.filter((name) => name !== role.name),
                );
              }}
            />
            {role.name}
          </label>
        ))}
      </div>
      {roleProblems.length > 0 && (
        // `data-field` is what `Editor.locate` maps `stages[i].active_roles[k]` to; one chip per
        // name, so the removal below is the only entry point for that name. The chips hold no
        // input - only `×` buttons - so the group itself is the focus target (`tabIndex={-1}`,
        // not in the tab order, with a name for screen readers) instead of a removal button that
        // Enter would fire.
        <div
          className="invalid-roles"
          data-field="active-roles"
          tabIndex={-1}
          role="group"
          aria-label="无法发布的 active roles"
        >
          {roleProblems.map((problem) => {
            const reason = problem.unknown
              ? problem.repeated
                ? '角色未声明（unknown_role），并且重复声明（duplicate_active_role），发布会被拒绝'
                : '未声明的角色（unknown_role），发布会被拒绝'
              : '重复声明（duplicate_active_role），只保留一项';
            return (
              <span
                className="invalid-role"
                key={`active-role-${problem.name}`}
              >
                {problem.name}
                {problem.count > 1 ? ` ×${problem.count}` : ''}
                <button
                  type="button"
                  className="icon"
                  title={reason}
                  aria-label={`移除${
                    problem.unknown ? '未声明' : '重复'
                  }的 active role ${problem.name}`}
                  onClick={() =>
                    setActiveRoles((roles) =>
                      // An unknown name is cleared entirely; a declared one keeps its first entry.
                      problem.unknown
                        ? roles.filter((item) => item !== problem.name)
                        : roles.filter(
                            (item, index) =>
                              item !== problem.name ||
                              index === roles.indexOf(problem.name),
                          ),
                    )
                  }
                >
                  ×
                </button>
              </span>
            );
          })}
          <span className="hint">
            未声明的名字发布时会被 unknown_role 拒绝，重复的名字会被
            duplicate_active_role 拒绝；复选框只能增减已声明的角色，所以它们在这里列出（每个名字一条）。
          </span>
        </div>
      )}
      <div className="field-label">stage 变量</div>
      <p className="hint">每次进入该 stage 重新初始化；自转移也会重置。</p>
      <VariablesEditor
        vars={stage.vars}
        readOnly={false}
        existing={stageVarsExisting}
        emptyHint="尚未声明变量"
        references={(name) => variableReferences(body, name, stage.name)}
        onChange={(vars, options) =>
          onChange(
            (current) =>
              updateStage(current, stage.name, (value) => {
                value.vars = vars;
              }),
            options,
          )
        }
      />
      <div className="field-label">事件</div>
      {stage.events.length === 0 && (
        <span className="hint">尚未声明事件；每个 stage 每种事件最多一个。</span>
      )}
      <ul className="selection-list">
        {stage.events.map((event, index) => (
          <li key={index}>
            <button
              type="button"
              className="selection-item"
              onClick={() =>
                onSelect({ kind: 'event', stage: stage.name, index })
              }
            >
              <span className="row-label">{eventKindLabel(event.event)}</span>
              <span className="row-detail">{compactScript(event.action)}</span>
            </button>
          </li>
        ))}
      </ul>
      <div className="action-add">
        <button
          type="button"
          className="link"
          disabled={unusedEvent === undefined}
          title={
            unusedEvent === undefined
              ? '四种事件都已声明'
              : '添加事件'
          }
          onClick={addEventHandler}
        >
          + 事件
        </button>
      </div>
      <div className="field-label">进入效果</div>
      {stage.created.length === 0 && (
        <span className="hint">每次进入该 stage 按顺序执行</span>
      )}
      <ul className="selection-list">
        {stage.created.map((effect, index) => (
          <li key={index}>
            <button
              type="button"
              className="selection-item"
              onClick={() =>
                onSelect({ kind: 'created', stage: stage.name, index })
              }
            >
              {effectDisplayLabel(effect)}
            </button>
          </li>
        ))}
      </ul>
      <div className="action-add">
        <button
          type="button"
          className="link"
          onClick={() => addEffect({ set_state: 'in_progress' })}
        >
          + set_state
        </button>
        <button
          type="button"
          className="link"
          onClick={() =>
            addEffect({
              create_child: {
                workflow: workflowIds[0] ?? '',
                title: '子 Task',
              },
            })
          }
        >
          + create_child
        </button>
      </div>

      <div className="field-label">转移</div>
      {stage.transitions.length === 0 ? (
        <span className="hint">
          从 stage 右侧手柄拖线到目标 stage 或「结束」创建转移。
        </span>
      ) : (
        <ul className="selection-list">
          {stage.transitions.map((transition, index) => {
            const pattern = approvalPattern(stage, transition);
            return (
              <li key={index}>
                <button
                  type="button"
                  className="selection-item"
                  onClick={() =>
                    onSelect({ kind: 'transition', stage: stage.name, index })
                  }
                >
                  <span className="row-label">
                    {pattern && (
                      <span className="template-mark" title="全员确认模板">
                        模板
                      </span>
                    )}
                    → {transition.to === ENDED_STAGE ? '结束' : transition.to}
                  </span>
                  <span className="row-detail">
                    on {compactScript(transition.on)}
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      )}

      <div className="template-block">
        {/*
          The switch is the only control that collapses the open form, so its disabled rule has to
          tell the two states apart. A stage with no active role cannot open a form that needs one
          (nothing to pick, nothing to generate), but an already-open form must stay closable: the
          panel lets the last active role be unchecked while the form is open (`referenced === 0`
          removes it without a confirm), which used to leave a disabled switch above a form with no
          option and a disabled 生成 - the only way out being to change the selection, which loses
          the stage too.
        */}
        <button
          type="button"
          className="link template-toggle"
          onClick={() => {
            resetApprovalForm();
            setApprovalOpen((open) => !open);
          }}
          disabled={!approvalOpen && stage.active_roles.length === 0}
          title={
            !approvalOpen && stage.active_roles.length === 0
              ? '先为 stage 选择 active roles'
              : undefined
          }
        >
          添加全员确认
        </button>
        {approvalOpen && (
          <div className="template-form">
            <p className="hint">
              生成一个 stage 变量、一个 operation 和一条转移；三项都可继续编辑。
            </p>
            <label className="field">
              角色
              <select
                value={approvalRoleValue}
                onChange={(event) => {
                  setApprovalRole(event.target.value);
                  setApprovalError(null);
                }}
              >
                {approvalRoles.map((role) => (
                  <option key={role} value={role}>
                    {role}
                  </option>
                ))}
              </select>
            </label>
            <label className="field">
              operation 名称
              <input
                value={approvalOperation}
                aria-invalid={approvalOperationProblem !== null || undefined}
                onChange={(event) => {
                  setApprovalOperation(event.target.value);
                  setApprovalError(null);
                }}
              />
            </label>
            {approvalOperationProblem !== null && (
              <p className="error-text">{approvalOperationProblem}</p>
            )}
            <label className="field">
              目标
              <select
                value={approvalTargetValue}
                onChange={(event) => {
                  setApprovalTarget(event.target.value);
                  setApprovalError(null);
                }}
              >
                {declaredStageNames.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
                <option value={ENDED_STAGE}>结束（ended）</option>
              </select>
            </label>
            <p className="hint">
              变量 approved（actor_set），operation 的 roles 只包含所选角色，
              转移追加到末尾。名称冲突时会自动追加后缀。
            </p>
            <button
              type="button"
              className="primary"
              onClick={applyApproval}
              disabled={
                approvalOperationProblem !== null || approvalRoleValue === ''
              }
              title={
                approvalOperationProblem ??
                (approvalRoleValue === ''
                  ? '先为 stage 选择 active roles'
                  : undefined)
              }
            >
              生成
            </button>
            {approvalError && (
              <p className="error-text">{approvalError}</p>
            )}
          </div>
        )}
      </div>

      <div className="row-actions">
        <button
          type="button"
          className="danger"
          disabled={incoming.length > 0}
          title={
            incoming.length > 0
              ? `仍被引用：${incoming.map((item) => item.label).join('；')}`
              : '删除 stage'
          }
          onClick={() => {
            // Everything the stage carries, not only its rows: `removeStage` also drops stage
            // variables, active roles and `reject_to` / `retry_to`, so counting four kinds let a
            // stage carrying only those read as empty and delete with no confirmation at all.
            // `stageContents` is the same list `stageCopySummary` puts in the "同名声明" notice,
            // so the two destructive deletes cannot answer this question two ways.
            const counts = stageContents(stage);
            const detail =
              counts.length > 0 ? `将一起删除：${counts.join('、')}。` : '';
            const initialNote = isInitial
              ? duplicateCopies > 0
                ? '初始 stage 仍由剩下那份同名 stage 承担。'
                : '删除后流程没有初始 stage，需要重新指定。'
              : '';
            if (
              (detail !== '' || initialNote !== '') &&
              !window.confirm(`删除 stage ${stage.name}？${detail}${initialNote}`)
            ) {
              return;
            }
            onChange((current) => removeStage(current, stage.name));
            onSelect(null);
          }}
        >
          删除 stage
        </button>
      </div>
      <ReferenceList
        hint="删除前需要先移除引用："
        references={incoming}
        onSelect={onSelect}
      />
    </section>
  );
}

function RoleInspector({
  body,
  index,
  role,
  readOnly,
  onChange,
  onSelect,
}: {
  body: WorkflowBody;
  index: number;
  role: RoleSpec;
  readOnly: boolean;
  onChange: BodyUpdate;
  onSelect(selection: Selection | null): void;
}) {
  const references = roleReferenceTargets(body, role.name);
  // A draft written through the API or copied from an older definition can already carry an
  // assignment publish refuses; the field has to show that too, not only a rejected edit.
  const storedProblem = assignmentProblem(role.assignment);
  const set = (mutate: (value: RoleSpec) => void, options?: EditOptions) =>
    onChange((current) => {
      const roles = current.roles.map((item) => ({ ...item }));
      mutate(roles[index]);
      return { ...current, roles };
    }, options);
  // The create path (`panels.tsx` `add()`) refuses an assignment that does not match
  // `[a-z][a-z0-9_]*`, and publish does too (`missing_assignment` / `invalid_assignment`). The
  // edit path has to reject the same values instead of writing them into the draft. The refusal
  // is answered to `KeyInput`, which shows it under this field only: the panel itself is reused
  // when the selection moves to another role, so a message kept here described the previous
  // role's value.
  const rename = (next: string): string | null => {
    const problem = assignmentProblem(next);
    if (problem) return problem;
    set((value) => (value.assignment = next), {
      label: `修改角色 ${role.name} assignment`,
    });
    return null;
  };

  if (readOnly) {
    return (
      <section className="inspector-section">
        <h3>角色</h3>
        <DocField label="name">{role.name}</DocField>
        <DocField label="类型">{ROLE_KIND_LABELS[role.kind]}</DocField>
        <DocField label="assignment">{role.assignment}</DocField>
      </section>
    );
  }

  return (
    <section className="inspector-section">
      <h3>角色</h3>
      <p className="stage-key" data-field="role-name">
        {role.name}
      </p>
      <p className="hint">
        角色 name 创建后不可修改：脚本以字符串引用角色，改名无法安全重写。
      </p>
      <label className="field">
        类型
        <select
          value={role.kind}
          onChange={(event) =>
            set((value) => (value.kind = event.target.value as RoleKind), {
              label: `修改角色 ${role.name} 类型`,
            })
          }
        >
          {ROLE_KINDS.map((kind) => (
            <option key={kind} value={kind}>
              {ROLE_KIND_LABELS[kind]}
            </option>
          ))}
        </select>
      </label>
      <KeyInput
        key={role.name}
        value={role.assignment}
        label="assignment"
        readOnly={false}
        field="role-assignment"
        invalid={storedProblem}
        onCommit={rename}
      />
      <p className="hint">智能体角色填 workflow，人类角色填身份；不能为空。</p>
      <div className="row-actions">
        <button
          type="button"
          className="danger"
          disabled={references.length > 0}
          title={
            references.length > 0
              ? `仍被使用：${references.map((item) => item.label).join('；')}`
              : '删除角色'
          }
          onClick={() => {
            const next = selectionAfterRoleDelete(index, body.roles.length);
            onChange((current) => ({
              ...current,
              roles: current.roles.filter((_, i) => i !== index),
            }));
            onSelect(next);
          }}
        >
          删除角色
        </button>
      </div>
      <ReferenceList
        hint="仍在使用："
        references={references}
        onSelect={onSelect}
      />
    </section>
  );
}

function Breadcrumb({
  body,
  selection,
  onSelect,
  onFocusStage,
}: {
  body: WorkflowBody;
  selection: Selection;
  onSelect(selection: Selection | null): void;
  onFocusStage?(stage: string): void;
}) {
  const stage =
    selection.kind === 'role' || selection.kind === 'taskvar'
      ? undefined
      : findStage(body, selection.stage);
  let leaf: string | null = null;
  if (selection.kind === 'role') {
    leaf = `角色 ${body.roles[selection.index]?.name ?? ''}`;
  } else if (selection.kind === 'taskvar') {
    leaf = `任务变量 ${selection.name}`;
  } else if (selection.kind === 'operation' && stage) {
    const operation = stage.operations[selection.index];
    leaf = `操作 ${operation?.display_name || operation?.name || ''}`;
  } else if (selection.kind === 'event' && stage) {
    leaf = `事件 ${stage.events[selection.index]?.event ?? ''}`;
  } else if (selection.kind === 'created') {
    leaf = `进入效果 ${selection.index + 1}`;
  } else if (selection.kind === 'transition' && stage) {
    const to = stage.transitions[selection.index]?.to;
    leaf = `转移 → ${to === ENDED_STAGE ? '结束' : to ?? ''}`;
  }
  return (
    <nav className="breadcrumb" aria-label="当前位置">
      <button type="button" className="link" onClick={() => onSelect(null)}>
        所有 stage
      </button>
      {stage && (
        <>
          <span className="crumb-sep">/</span>
          <button
            type="button"
            className="link"
            onClick={() =>
              onFocusStage
                ? onFocusStage(stage.name)
                : onSelect({ kind: 'stage', stage: stage.name })
            }
          >
            {stage.name}
          </button>
        </>
      )}
      {leaf && (
        <>
          <span className="crumb-sep">/</span>
          <span className="crumb-leaf">{leaf}</span>
        </>
      )}
    </nav>
  );
}

function StageNav({
  body,
  validation,
  readOnly,
  onFocusStage,
}: {
  body: WorkflowBody;
  validation: Validation | null;
  readOnly: boolean;
  onFocusStage(stage: string): void;
}) {
  const [filter, setFilter] = useState('');
  // The input below is the only place `filter` can be cleared, and the empty state tells the
  // author to clear it. "More than 12 stages" cannot be the only condition for showing it:
  // `body.stages` can shrink under a mounted `StageNav` (undoing a new stage in `Editor`), which
  // used to take the box away while `filter` stayed - leaving an empty list, a message pointing at
  // a box that was gone, and every remaining stage unreachable. A non-empty filter therefore keeps
  // the box on screen, and the list is filtered exactly when the box is shown.
  // One row per name: a duplicated name is one stage as far as the canvas, the layout and
  // `Selection` are concerned (`model.ts::declaredStages`), and two rows keyed by the same name
  // both selected the first declaration.
  const declared = declaredStages(body);
  const filterShown = declared.length > 12 || filter !== '';
  const needle = filterShown ? filter.trim().toLowerCase() : '';
  const stages = declared.filter((stage) =>
    stage.name.toLowerCase().includes(needle),
  );
  const counts = new Map<string, { errors: number; warnings: number }>();
  const add = (path: string, key: 'errors' | 'warnings') => {
    const match = /^stages\[(\d+)\]/.exec(path);
    if (!match) return;
    const stage = body.stages[Number(match[1])];
    if (!stage) return;
    counts.set(stage.name, {
      errors: counts.get(stage.name)?.errors ?? 0,
      warnings: counts.get(stage.name)?.warnings ?? 0,
      [key]: (counts.get(stage.name)?.[key] ?? 0) + 1,
    });
  };
  validation?.errors.forEach((issue) => add(issue.path, 'errors'));
  validation?.warnings.forEach((issue) => add(issue.path, 'warnings'));
  return (
    <div className="stage-nav">
      <p className="sidebar-empty">
        {readOnly
          ? '选择一个 stage 或对象查看详情。'
          : '选择一个对象开始编辑。拖动卡片调整布局，从右侧手柄拉出转移。'}
      </p>
      {filterShown && (
        <input
          value={filter}
          placeholder="筛选 stage"
          aria-label="筛选 stage"
          onChange={(event) => setFilter(event.target.value)}
        />
      )}
      <ul className="stage-nav-list">
        {stages.map((stage) => {
          const issue = counts.get(stage.name);
          return (
            <li key={stage.name}>
              <button
                type="button"
                className="stage-nav-item"
                onClick={() => onFocusStage(stage.name)}
              >
                <span>{stage.name}</span>
                {body.initial_stage === stage.name && (
                  <span className="pill">初始</span>
                )}
                <span className="spacer" />
                {issue?.errors ? (
                  <span className="issue-count error">{issue.errors}</span>
                ) : null}
                {issue?.warnings ? (
                  <span className="issue-count warning">
                    {issue.warnings}
                  </span>
                ) : null}
                <span className="hint">
                  {stage.operations.length} 操作 · {stage.transitions.length}{' '}
                  转移
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {stages.length === 0 &&
        (body.stages.length === 0 ? (
          <p className="hint">还没有 stage。</p>
        ) : (
          <p className="hint">
            没有匹配的 stage：没有 name 包含 {JSON.stringify(filter.trim())}。
            清空筛选框即可看到全部 {declared.length} 个 stage。
          </p>
        ))}
    </div>
  );
}

export function Inspector({
  body,
  selection,
  readOnly,
  workflowIds,
  validation,
  onChange,
  onSelect,
  onFocusStage,
  onFocusField,
  onStageRenamed,
}: {
  body: WorkflowBody;
  selection: Selection | null;
  readOnly: boolean;
  workflowIds: string[];
  validation: Validation | null;
  onChange: BodyUpdate;
  onSelect(selection: Selection | null): void;
  onFocusStage?(stage: string): void;
  onFocusField?(field: string, stage?: string): void;
  onStageRenamed?(from: string, to: string): void;
}) {
  if (selection === null) {
    return (
      <div className="inspector">
        <StageNav
          body={body}
          validation={validation}
          readOnly={readOnly}
          onFocusStage={(stage) => {
            if (onFocusStage) onFocusStage(stage);
            else onSelect({ kind: 'stage', stage });
          }}
        />
      </div>
    );
  }
  if (selection.kind === 'taskvar') {
    return (
      <div className="inspector">
        <Breadcrumb body={body} selection={selection} onSelect={onSelect} />
        <p className="sidebar-empty">
          任务变量在下方“任务变量”面板中编辑；当前选中 {selection.name}。
        </p>
      </div>
    );
  }
  if (selection.kind === 'role') {
    const role = body.roles[selection.index];
    if (!role) return <p className="sidebar-empty">角色已不存在。</p>;
    return (
      <div className="inspector">
        <Breadcrumb body={body} selection={selection} onSelect={onSelect} />
        <RoleInspector
          body={body}
          index={selection.index}
          role={role}
          readOnly={readOnly}
          onChange={onChange}
          onSelect={onSelect}
        />
      </div>
    );
  }
  const stage = findStage(body, selection.stage);
  if (!stage) return <p className="sidebar-empty">stage 已不存在。</p>;

  let content: ReactNode;
  if (selection.kind === 'stage') {
    // `key` binds the panel to the stage it shows: `StageInspector` and the panels under it hold
    // per-object state (the approval form's role/operation/target and its error, and
    // `VariablesEditor`'s draft rows and its rename notice). Switching from stage A to stage B
    // keeps the same element type and position in the tree, so React reused the instance and
    // that state came along: the approval form stayed open with A's role (not one of B's active
    // roles, so the select showed blank and `applyApprovalTemplate` refused the generation), and
    // A's `approvalError` / "N 处脚本仍使用旧名称" notice was shown under B's fields. Remounting
    // on the stage name makes every one of them start from the new stage.
    content = (
      <StageInspector
        key={stage.name}
        body={body}
        stage={stage}
        readOnly={readOnly}
        workflowIds={workflowIds}
        onChange={onChange}
        onSelect={onSelect}
        onFocusField={onFocusField}
        onStageRenamed={onStageRenamed}
      />
    );
  } else if (selection.kind === 'operation') {
    const operation = stage.operations[selection.index];
    content = operation ? (
      <OperationInspector
        body={body}
        stage={stage}
        index={selection.index}
        operation={operation}
        update={onChange}
        readOnly={readOnly}
        workflowIds={workflowIds}
        onSelect={onSelect}
      />
    ) : (
      <p className="sidebar-empty">操作已不存在。</p>
    );
  } else if (selection.kind === 'event') {
    const event = stage.events[selection.index];
    content = event ? (
      <EventInspector
        body={body}
        stage={stage}
        index={selection.index}
        event={event}
        update={onChange}
        readOnly={readOnly}
        workflowIds={workflowIds}
        onSelect={onSelect}
      />
    ) : (
      <p className="sidebar-empty">事件已不存在。</p>
    );
  } else if (selection.kind === 'created') {
    const effect = stage.created[selection.index];
    content = effect ? (
      <CreatedInspector
        // Same reason as `StageInspector`'s key: the panel holds per-object state, and the title
        // editor under it holds the segment it refused a value in. Switching from one entry
        // effect to another keeps the same element type and position, so React reused the
        // instance and that refusal came along - the second effect showed a reason for an id or
        // offset it never received, because its own value at that index happened to be the same.
        key={`${stage.name}:${selection.index}`}
        body={body}
        stage={stage}
        index={selection.index}
        effect={effect}
        update={onChange}
        readOnly={readOnly}
        workflowIds={workflowIds}
        validation={validation}
        onSelect={onSelect}
      />
    ) : (
      <p className="sidebar-empty">进入效果已不存在。</p>
    );
  } else {
    const transition = stage.transitions[selection.index];
    content = transition ? (
      <TransitionInspector
        body={body}
        stage={stage}
        index={selection.index}
        transition={transition}
        update={onChange}
        readOnly={readOnly}
        workflowIds={workflowIds}
        onSelect={onSelect}
        onFocusField={onFocusField}
      />
    ) : (
      <p className="sidebar-empty">转移已不存在。</p>
    );
  }

  return (
    <div className="inspector">
      <Breadcrumb
        body={body}
        selection={selection}
        onSelect={onSelect}
        onFocusStage={onFocusStage}
      />
      {content}
    </div>
  );
}
