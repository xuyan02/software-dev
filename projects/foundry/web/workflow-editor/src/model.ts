import type {
  CreatedEffect,
  EventKind,
  OperationSpec,
  RoleKind,
  RoleSpec,
  TransitionSpec,
  WorkflowBody,
  WorkflowStage,
} from './types';

export interface EditOptions {
  /** Merge consecutive edits of the same field into one undo step. */
  coalesce?: boolean;
  /** Human-readable undo label, e.g. "修改 action". */
  label?: string;
}

export type Selection =
  | { kind: 'stage'; stage: string }
  | { kind: 'operation'; stage: string; index: number }
  | { kind: 'event'; stage: string; index: number }
  | { kind: 'created'; stage: string; index: number }
  | { kind: 'transition'; stage: string; index: number }
  | { kind: 'role'; index: number }
  | { kind: 'taskvar'; name: string };

export const START_NODE = '__start';
export const END_NODE = '__end';

/** The virtual stage that completes a task. It is never a declared stage. */
export const ENDED_STAGE = 'ended';

/** Built-in task-level string variable, written on completion. */
export const RESULT_VARIABLE = 'result';

/**
 * The script language's reserved words: `RESERVED` in `crates/domain/src/task/script.rs`.
 *
 * The lexer turns every one of them into a keyword token, so a variable with such a name can
 * never be read or written from a script, and publish refuses it with `script_reserved_name`
 * (`crates/domain/src/task/definition/validate.rs`). The reference walker in this module reads
 * the same language, so the list has to stay in step with the compiler's.
 */
export const SCRIPT_RESERVED_WORDS: readonly string[] = [
  'if',
  'else',
  'add',
  'to',
  'and',
  'or',
  'not',
  'true',
  'false',
  'null',
  'task',
  'event',
  'active_actors',
  'count_children',
  'count_active_children',
  'count_failed_children',
  'count_abandoned_children',
  'create_issue',
  RESULT_VARIABLE,
];

export function isReservedScriptWord(value: string): boolean {
  return SCRIPT_RESERVED_WORDS.includes(value);
}

/** `MAX_DISPLAY_NAME_LEN` in `crates/domain/src/task/definition/validate.rs`. */
export const MAX_DISPLAY_NAME_LEN = 100;

/**
 * Why a `display_name` would fail publish (`invalid_display_name`), or `null` when it is fine.
 *
 * The check counts characters the way the server does (`chars().count()`), so a 101-character
 * name is refused here as well instead of being written into a draft that can never publish.
 */
export function displayNameProblem(value: string): string | null {
  if (value.trim() === '') {
    return '显示名不能为空（发布校验会以 invalid_display_name 拒绝）。';
  }
  if ([...value].length > MAX_DISPLAY_NAME_LEN) {
    return `显示名不能超过 ${MAX_DISPLAY_NAME_LEN} 个字符（当前 ${[...value].length} 个）。`;
  }
  return null;
}

/** `MAX_DESCRIPTION_LEN` in `crates/domain/src/task/definition/validate.rs`. */
export const MAX_DESCRIPTION_LEN = 1000;

/**
 * Why an operation `description` would fail publish (`invalid_description`), or `null`.
 *
 * Same rule as `displayNameProblem` and for the same reason: `publish` validates the draft body
 * as it is, so an empty description is a publish error, not a missing optional field.
 */
export function descriptionProblem(value: string): string | null {
  if (value.trim() === '') {
    return '说明不能为空（发布校验会以 invalid_description 拒绝）。';
  }
  if ([...value].length > MAX_DESCRIPTION_LEN) {
    return `说明不能超过 ${MAX_DESCRIPTION_LEN} 个字符（当前 ${[...value].length} 个）。`;
  }
  return null;
}

/**
 * The name rules a variable must satisfy wherever it is declared, i.e. the ones publish
 * enforces through `validate_var` (`invalid_variable_name`, `script_reserved_name`) plus the
 * built-in `result`.
 *
 * Every panel that creates or renames a variable (task scope, stage scope) and every existing
 * row uses this, so a name that can be saved but never published cannot be produced - or, for
 * a draft written through the API, stay unmarked.
 */
export function variableNameProblem(candidate: string): string | null {
  if (!isKey(candidate)) {
    return '变量名必须以小写字母开头，只能包含小写字母、数字和下划线。';
  }
  if (candidate === RESULT_VARIABLE) {
    return 'result 是内置任务级 string 变量，不能声明为变量。';
  }
  if (isReservedScriptWord(candidate)) {
    return `${candidate} 是脚本语言的保留字，脚本里无法引用它；发布校验会以 script_reserved_name 拒绝。`;
  }
  return null;
}

/**
 * The operation names a workflow may not declare: the platform commands
 * `START_OPERATION` / `ACCEPT_OPERATION` / `REJECT_OPERATION` / `RETRY_OPERATION` /
 * `ABANDON_OPERATION` (`crates/domain/src/task/model.rs`).
 *
 * `validate.rs` refuses them with `reserved_operation`: `start` / `accept` / `reject` are what
 * the platform itself sends, and `retry` / `abandon` are intercepted by the runtime before a
 * workflow operation of that name (`runtime.rs`), so a declared operation of that name could
 * never be called - or would have its action replaced. All five match `isKey`, so the shape
 * check alone lets them through.
 */
export const RESERVED_OPERATION_NAMES: readonly string[] = [
  'start',
  'accept',
  'reject',
  'retry',
  'abandon',
];

/**
 * The name rules an operation must satisfy: the ones publish enforces through
 * `invalid_operation` and `reserved_operation`.
 *
 * Both the rename path and every existing row use this, so a name that can be saved but never
 * published (or never called) cannot be produced - and one written through the API cannot stay
 * unmarked.
 */
export function operationNameProblem(candidate: string): string | null {
  if (!isKey(candidate)) {
    return '操作 name 必须以小写字母开头，只能包含小写字母、数字和下划线。';
  }
  if (RESERVED_OPERATION_NAMES.includes(candidate)) {
    return `${candidate} 是平台命令的保留名（start / accept / reject / retry / abandon），发布校验会以 reserved_operation 拒绝。`;
  }
  return null;
}

export const EVENT_KINDS: EventKind[] = [
  'task.created',
  'task.state_changed',
  'child.created',
  'child.state_changed',
];

export const EVENT_KIND_LABELS: Record<EventKind, string> = {
  'task.created': '任务创建',
  'task.state_changed': '任务状态变化',
  'child.created': '子任务创建',
  'child.state_changed': '子任务状态变化',
};

export const TASK_STATE_LABELS: Record<string, string> = {
  pending: 'pending（待处理）',
  in_progress: 'in_progress（进行中）',
  failed: 'failed（可重试失败）',
};

export const ROLE_KIND_LABELS = {
  human: '人类',
  agent: '智能体',
} as const;

export function taskStateLabel(state: string): string {
  return TASK_STATE_LABELS[state] ?? state;
}

export function eventKindLabel(kind: EventKind): string {
  return `${kind}（${EVENT_KIND_LABELS[kind]}）`;
}

export function truncate(value: string, max = 40): string {
  return value.length > max ? `${value.slice(0, max - 1)}…` : value;
}

export function sameSelection(
  left: Selection | null,
  right: Selection | null,
): boolean {
  if (left === null || right === null) return left === right;
  if (left.kind !== right.kind) return false;
  switch (left.kind) {
    case 'role':
      return left.index === (right as { index: number }).index;
    case 'taskvar':
      return left.name === (right as { name: string }).name;
    default: {
      const other = right as { stage: string; index?: number };
      if (left.stage !== other.stage) return false;
      return (
        (left.kind === 'stage' && right.kind === 'stage') ||
        (left.kind !== 'stage' &&
          right.kind !== 'stage' &&
          'index' in left &&
          left.index === other.index)
      );
    }
  }
}

export function isKey(value: string): boolean {
  return /^[a-z][a-z0-9_]*$/.test(value);
}

/**
 * Error text for a role `assignment`, which is the rule publish enforces
 * (`missing_assignment` / `invalid_assignment`). The role panel's create and edit paths both
 * refuse the same values, so they show the same sentence.
 */
export const ASSIGNMENT_HINT =
  'assignment 不能为空，必须以小写字母开头，只能包含小写字母、数字和下划线。';

export function findStage(
  body: WorkflowBody,
  name: string,
): WorkflowStage | undefined {
  return body.stages.find((stage) => stage.name === name);
}

/**
 * The name rules a stage must satisfy: the ones publish enforces through `invalid_stage_name`,
 * `reserved_stage_name` and `duplicate_stage_name`.
 *
 * The rename path and the stored value both use this, so a draft written through the API with a
 * name publish refuses cannot stay unmarked in the inspector - the same rule every other field of
 * the panel already follows (`operationNameProblem`, `storedProblem` for a role assignment).
 * `current` is the name the panel's own stage carries: when `candidate` is that stored name a
 * second copy is the duplicate (`validate.rs` reports the second declaration), while a rename
 * candidate that no stage carries yet is already a duplicate as soon as one does.
 */
export function stageNameProblem(
  body: WorkflowBody,
  candidate: string,
  current?: string,
): string | null {
  if (!isKey(candidate)) {
    return 'stage name 必须以小写字母开头，只能包含小写字母、数字和下划线。';
  }
  if (candidate === ENDED_STAGE) {
    return `${ENDED_STAGE} 是保留的虚拟 stage，不能用作 stage name。`;
  }
  const carriers = body.stages.filter((stage) => stage.name === candidate).length;
  if (carriers > (candidate === current ? 1 : 0)) {
    return `stage ${candidate} 已存在。`;
  }
  return null;
}

export function updateStage(
  body: WorkflowBody,
  name: string,
  update: (stage: WorkflowStage) => void,
): WorkflowBody {
  return {
    ...body,
    stages: body.stages.map((stage) => {
      if (stage.name !== name) return stage;
      const copy = structuredClone(stage);
      update(copy);
      return copy;
    }),
  };
}

export function updateOperation(
  body: WorkflowBody,
  stage: string,
  index: number,
  update: (operation: OperationSpec) => void,
): WorkflowBody {
  return updateStage(body, stage, (current) => {
    const operation = current.operations[index];
    if (operation) update(operation);
  });
}

export function updateEvent(
  body: WorkflowBody,
  stage: string,
  index: number,
  update: (event: WorkflowStage['events'][number]) => void,
): WorkflowBody {
  return updateStage(body, stage, (current) => {
    const event = current.events[index];
    if (event) update(event);
  });
}

export function updateTransition(
  body: WorkflowBody,
  stage: string,
  index: number,
  update: (transition: TransitionSpec) => void,
): WorkflowBody {
  return updateStage(body, stage, (current) => {
    const transition = current.transitions[index];
    if (transition) update(transition);
  });
}

export function addOperation(
  body: WorkflowBody,
  stage: string,
  operation: OperationSpec,
): [WorkflowBody, number] {
  const index = findStage(body, stage)?.operations.length ?? 0;
  return [
    updateStage(body, stage, (value) => {
      value.operations.push(operation);
    }),
    index,
  ];
}

export function uniqueOperationName(stage: WorkflowStage | undefined): string {
  const used = new Set(stage?.operations.map((operation) => operation.name));
  for (let index = 1; ; index += 1) {
    const name = `operation_${index}`;
    if (!used.has(name)) return name;
  }
}

export function addEvent(
  body: WorkflowBody,
  stage: string,
  event: WorkflowStage['events'][number],
): [WorkflowBody, number] {
  const index = findStage(body, stage)?.events.length ?? 0;
  return [
    updateStage(body, stage, (value) => {
      value.events.push(event);
    }),
    index,
  ];
}

export function addCreated(
  body: WorkflowBody,
  stage: string,
  effect: CreatedEffect,
): [WorkflowBody, number] {
  const index = findStage(body, stage)?.created.length ?? 0;
  return [
    updateStage(body, stage, (value) => {
      value.created.push(effect);
    }),
    index,
  ];
}

export function addTransition(
  body: WorkflowBody,
  stage: string,
  transition: TransitionSpec,
): [WorkflowBody, number] {
  const index = findStage(body, stage)?.transitions.length ?? 0;
  return [
    updateStage(body, stage, (value) => {
      value.transitions.push(transition);
    }),
    index,
  ];
}

/**
 * Renames a stage and every reference to it: `initial_stage`, transition
 * targets and the per-stage `reject_to` / `retry_to` references.
 */
export function renameStage(
  body: WorkflowBody,
  from: string,
  to: string,
): WorkflowBody {
  return {
    ...body,
    initial_stage: body.initial_stage === from ? to : body.initial_stage,
    stages: body.stages.map((stage) => {
      const copy = structuredClone(stage);
      if (copy.name === from) copy.name = to;
      if (copy.reject_to === from) copy.reject_to = to;
      if (copy.retry_to === from) copy.retry_to = to;
      for (const transition of copy.transitions) {
        if (transition.to === from) transition.to = to;
      }
      return copy;
    }),
  };
}

export function uniqueStageName(body: WorkflowBody): string {
  for (let index = 1; ; index += 1) {
    const name = `stage_${index}`;
    if (!findStage(body, name)) return name;
  }
}

export function moveItem<T>(items: T[], index: number, delta: number): void {
  const target = index + delta;
  if (target < 0 || target >= items.length) return;
  const [item] = items.splice(index, 1);
  items.splice(target, 0, item);
}

type RowKind = 'operation' | 'event' | 'created' | 'transition';

/** Selection after deleting a row: next, then previous, then the stage. */
export function selectionAfterRowDelete(
  kind: RowKind,
  stage: string,
  index: number,
  count: number,
): Selection {
  if (count <= 1) return { kind: 'stage', stage };
  const next = index >= count - 1 ? count - 2 : index;
  return { kind, stage, index: next };
}

/** Selection after deleting a role. */
export function selectionAfterRoleDelete(
  index: number,
  count: number,
): Selection | null {
  if (count <= 1) return null;
  return { kind: 'role', index: index >= count - 1 ? count - 2 : index };
}

/** Selection after reordering a row; the object moves, not the selection. */
export function selectionAfterRowMove(
  kind: RowKind,
  stage: string,
  index: number,
  delta: number,
  count: number,
): Selection {
  const target = Math.min(Math.max(index + delta, 0), count - 1);
  return { kind, stage, index: target };
}

export function effectKind(
  effect: CreatedEffect,
): 'set_state' | 'create_child' {
  return 'set_state' in effect ? 'set_state' : 'create_child';
}

export function effectLabel(effect: CreatedEffect): string {
  if ('set_state' in effect) return `状态 → ${effect.set_state}`;
  return `创建子 Task ${effect.create_child.workflow}`;
}

export function compactScript(source: string): string {
  const text = source.trim().split('\n')[0]?.trim() ?? '';
  return text === '' ? '（空）' : text;
}

export interface FlowEdge {
  id: string;
  source: string;
  target: string;
  label: string;
  selection: Selection | null;
  /** Index among transitions with the same source and target. */
  parallelIndex: number;
  parallelCount: number;
}

export function deriveEdges(body: WorkflowBody): FlowEdge[] {
  const stages = new Set(body.stages.map((stage) => stage.name));
  const edges: FlowEdge[] = [];
  if (body.initial_stage && stages.has(body.initial_stage)) {
    edges.push({
      id: 'start',
      source: START_NODE,
      target: body.initial_stage,
      label: '开始',
      selection: { kind: 'stage', stage: body.initial_stage },
      parallelIndex: 0,
      parallelCount: 1,
    });
  }
  const groups = new Map<string, number>();
  for (const stage of body.stages) {
    stage.transitions.forEach((transition) => {
      const key = `${stage.name}\u0000${transition.to}`;
      groups.set(key, (groups.get(key) ?? 0) + 1);
    });
  }
  const seen = new Map<string, number>();
  for (const stage of body.stages) {
    stage.transitions.forEach((transition, index) => {
      const target =
        transition.to === ENDED_STAGE ? END_NODE : transition.to;
      if (target !== END_NODE && !stages.has(target)) return;
      const key = `${stage.name}\u0000${transition.to}`;
      const parallelIndex = seen.get(key) ?? 0;
      seen.set(key, parallelIndex + 1);
      edges.push({
        id: `t:${stage.name}:${index}`,
        source: stage.name,
        target,
        label: truncate(compactScript(transition.on), 40),
        selection: { kind: 'transition', stage: stage.name, index },
        parallelIndex,
        parallelCount: groups.get(key) ?? 1,
      });
    });
  }
  return edges;
}

export type TitleSegment =
  | { kind: 'text'; text: string }
  | { kind: 'field'; field: 'task.title' }
  | { kind: 'count'; workflow: string; offset: number };

const TITLE_FIELDS = ['task.title'] as const;

function parseTitleExpression(expression: string): TitleSegment | null {
  const value = expression.trim();
  const field = TITLE_FIELDS.find((candidate) => candidate === value);
  if (field) return { kind: 'field', field };
  if (!value.startsWith('count_children(')) return null;
  const rest = value.slice('count_children('.length);
  const close = rest.indexOf(')');
  if (close < 0) return null;
  const argument = rest.slice(0, close).trim();
  if (!argument.startsWith("'") || !argument.endsWith("'")) return null;
  const workflow = argument.slice(1, -1);
  if (!isKey(workflow)) return null;
  const tail = rest.slice(close + 1).trim();
  let offset = 0;
  if (tail !== '') {
    if (!tail.startsWith('+')) return null;
    const parsed = Number(tail.slice(1).trim());
    if (!Number.isInteger(parsed) || parsed < 0) return null;
    offset = parsed;
  }
  return { kind: 'count', workflow, offset };
}

export function parseTitle(raw: string): TitleSegment[] | null {
  const segments: TitleSegment[] = [];
  let text = '';
  let index = 0;
  while (index < raw.length) {
    const character = raw[index];
    if (character === '{' && raw[index + 1] === '{') {
      text += '{';
      index += 2;
      continue;
    }
    if (character === '}' && raw[index + 1] === '}') {
      text += '}';
      index += 2;
      continue;
    }
    if (character === '{') {
      const close = raw.indexOf('}', index + 1);
      if (close < 0) return null;
      if (text !== '') {
        segments.push({ kind: 'text', text });
        text = '';
      }
      const segment = parseTitleExpression(raw.slice(index + 1, close));
      if (!segment) return null;
      segments.push(segment);
      index = close + 1;
      continue;
    }
    if (character === '}') return null;
    text += character;
    index += 1;
  }
  if (text !== '') segments.push({ kind: 'text', text });
  return segments;
}

export function serializeTitle(segments: TitleSegment[]): string {
  return segments
    .map((segment) => {
      if (segment.kind === 'text') {
        return segment.text.replaceAll('{', '{{').replaceAll('}', '}}');
      }
      if (segment.kind === 'field') return `{${segment.field}}`;
      const offset = segment.offset === 0 ? '' : ` + ${segment.offset}`;
      return `{count_children('${segment.workflow}')${offset}}`;
    })
    .join('');
}

/** The role kinds a role may take; the only list the two kind selects render from. */
export const ROLE_KINDS: RoleKind[] = ['human', 'agent'];

/** Machine summary used by diffs and tests. */
export function roleSummary(role: RoleSpec): string {
  return `${role.kind} · ${role.assignment}`;
}

/** Human-readable summary used in panels. */
export function roleSummaryLabel(role: RoleSpec): string {
  return `${ROLE_KIND_LABELS[role.kind]} · ${role.assignment}`;
}

export function effectDisplayLabel(effect: CreatedEffect): string {
  if ('set_state' in effect) return `设置状态 → ${taskStateLabel(effect.set_state)}`;
  return `创建子 Task「${effect.create_child.workflow}」`;
}

/**
 * Names used by every stage, for checking task-variable collisions.
 *
 * Only task variables are shadowed by stage variables (`variable_shadows_task_variable`); two
 * stages may declare the same name and keep their own copy (RFC 0006 §3.1). This list is
 * therefore for the task-variable panel, not for a stage panel's own name check.
 */
export function stageVarNames(body: WorkflowBody): string[] {
  const names = new Set<string>();
  for (const stage of body.stages) {
    for (const name of Object.keys(stage.vars)) names.add(name);
  }
  return [...names];
}

/** Any whitespace, which may separate two script tokens (RFC 0007 §2.1). */
const SCRIPT_WHITESPACE = /\s/;

function isScriptIdentStart(ch: string): boolean {
  return ch >= 'a' && ch <= 'z';
}

function isScriptIdentPart(ch: string): boolean {
  return isScriptIdentStart(ch) || (ch >= '0' && ch <= '9') || ch === '_';
}

/** Index after the whitespace and `//` comments at `index`. */
function skipScriptTrivia(source: string, index: number): number {
  let cursor = index;
  while (cursor < source.length) {
    const character = source[cursor];
    if (character === '/' && source[cursor + 1] === '/') {
      while (cursor < source.length && source[cursor] !== '\n') cursor += 1;
      continue;
    }
    if (!SCRIPT_WHITESPACE.test(character)) break;
    cursor += 1;
  }
  return cursor;
}

/** Index after the string literal starting at `index`. */
function skipScriptString(source: string, index: number): number {
  let cursor = index + 1;
  while (cursor < source.length) {
    const character = source[cursor];
    // A newline closes a literal the lexer would reject; keep scanning past it.
    if (character === '\n') return cursor;
    if (character === '\\') {
      cursor += 2;
      continue;
    }
    if (character === "'") return cursor + 1;
    cursor += 1;
  }
  return cursor;
}

/**
 * Index after a `create_issue(...)` argument list starting at `index` (which has to sit on the
 * `(`), or `null` when the text does not have that shape.
 *
 * The compiler reads `create_issue` arguments as `key = 'value'` pairs and requires an
 * identifier token for the key (`crates/domain/src/task/script.rs::create_issue_statement`), so
 * those keys are never in `reads` / `writes`: `create_issue(kind = 'bug', title = '标题')` uses
 * no variable called `title`, and a variable may be named `title` (`variableNameProblem` only
 * refuses the reserved words). The same loop eats `)` before reading a key, so the list may also
 * be empty or end with a comma - `create_issue(kind = 'bug', title = '标题',)` is a valid script
 * and has to skip the same way, otherwise its argument names stayed references. `null` keeps the
 * caller on the plain scan whenever the text is not exactly that shape - `==` instead of `=`, a
 * non-literal value, an unclosed list - so an unusual or broken script is scanned the old way
 * instead of hiding a reference.
 */
function skipCreateIssueArguments(source: string, index: number): number | null {
  let cursor = skipScriptTrivia(source, index);
  if (source[cursor] !== '(') return null;
  cursor = skipScriptTrivia(source, cursor + 1);
  if (source[cursor] === ')') return cursor + 1;
  for (;;) {
    if (!isScriptIdentStart(source[cursor])) return null;
    while (cursor < source.length && isScriptIdentPart(source[cursor])) cursor += 1;
    cursor = skipScriptTrivia(source, cursor);
    if (source[cursor] !== '=') return null;
    cursor = skipScriptTrivia(source, cursor + 1);
    if (source[cursor] !== "'") return null;
    cursor = skipScriptString(source, cursor);
    // A literal the lexer would reject (an unclosed one) is not the shape above.
    if (source[cursor - 1] !== "'") return null;
    cursor = skipScriptTrivia(source, cursor);
    if (source[cursor] === ',') {
      cursor = skipScriptTrivia(source, cursor + 1);
      // A trailing comma is valid: the compiler's loop eats `)` before the next key.
      if (source[cursor] === ')') return cursor + 1;
      continue;
    }
    return source[cursor] === ')' ? cursor + 1 : null;
  }
}

/**
 * Scans the identifiers of a script, stopping as soon as `visit` returns true.
 *
 * The script lexer skips whitespace, `//` comments and string literals, so a reference is an
 * identifier token, not an occurrence of the text: a name inside a comment or another literal
 * is not one. `member` reports that the identifier directly follows a `.`, which makes it a path
 * segment (`task.state`) instead of a variable; `end` is the index just past the identifier.
 * The argument names of `create_issue` are skipped for the same reason: they are keys, not
 * variables (see `skipCreateIssueArguments`).
 */
function scanScriptIdents(
  source: string,
  visit: (name: string, end: number, member: boolean) => boolean,
): boolean {
  let index = 0;
  let member = false;
  while (index < source.length) {
    index = skipScriptTrivia(source, index);
    if (index >= source.length) break;
    const character = source[index];
    if (character === "'") {
      index = skipScriptString(source, index);
      member = false;
      continue;
    }
    if (isScriptIdentStart(character)) {
      const start = index;
      while (index < source.length && isScriptIdentPart(source[index])) {
        index += 1;
      }
      const ident = source.slice(start, index);
      const matched = visit(ident, index, member);
      if (!member && ident === 'create_issue') {
        const afterArguments = skipCreateIssueArguments(source, index);
        if (afterArguments !== null) index = afterArguments;
      }
      if (matched) return true;
      member = false;
      continue;
    }
    member = character === '.';
    index += 1;
  }
  return false;
}

/**
 * Whether a script uses a variable, by reading it or by assigning it.
 *
 * Whole identifiers only, and not path segments: for a variable called `state`, `task.state` is
 * not a use. `create_issue`'s argument names are not uses either - they are keys, so a variable
 * called `title` is not referenced by `create_issue(kind = 'bug', title = '标题')`. This is the
 * rule the server compiles the same scripts with (`reads` / `writes` in
 * crates/domain/src/task/script.rs), so the delete confirmation and the rename hint list exactly
 * the fields that would break, instead of any field that happens to contain the name.
 */
function scriptUsesVariable(source: string, name: string): boolean {
  return scanScriptIdents(
    source,
    (ident, _end, member) => !member && ident === name,
  );
}

/**
 * Script references to a variable. Stage variables are only visible inside
 * their own stage; task variables are visible everywhere.
 */
export function variableReferences(
  body: WorkflowBody,
  name: string,
  stageName?: string,
): string[] {
  const references: string[] = [];
  for (const stage of body.stages) {
    if (stageName !== undefined && stage.name !== stageName) continue;
    stage.operations.forEach((operation, index) => {
      if (scriptUsesVariable(operation.action, name)) {
        references.push(
          `${stage.name} 的操作 ${operation.name || index + 1} 的 action`,
        );
      }
    });
    stage.events.forEach((event, index) => {
      if (scriptUsesVariable(event.action, name)) {
        references.push(
          `${stage.name} 的事件 ${event.event}（第 ${index + 1} 个）的 action`,
        );
      }
    });
    stage.transitions.forEach((transition, index) => {
      if (scriptUsesVariable(transition.on, name)) {
        references.push(`${stage.name} 的转移 ${index + 1} 的 on`);
      }
      if (scriptUsesVariable(transition.action, name)) {
        references.push(`${stage.name} 的转移 ${index + 1} 的 action`);
      }
    });
  }
  return references;
}

export interface ReferenceTarget {
  label: string;
  selection: Selection;
}

/**
 * Clickable references that block deleting a stage: another stage's `transition.to`, or another
 * stage's `reject_to` / `retry_to`.
 *
 * References the stage holds itself are not included, and `initial_stage` is not either: none of
 * them can be left dangling by the delete. Deleting a stage removes its own transitions and its
 * own `reject_to` / `retry_to` (and clears `initial_stage`, see `StageInspector`), so listing them
 * would only make the stage undeletable - the self link selects the stage that is already
 * selected, which is a dead end for the "remove the reference first" hint. Same rule for the
 * labels of the remaining kinds: `reject_to` is where `reject` re-enters (the failure path is
 * `retry_to`), so each field is listed under its own name instead of a shared "recovery" label.
 * A selection carries no field, so a `reject_to` / `retry_to` link selects the owning stage,
 * whose panel holds the reference (and the publish error focuses it there).
 */
export function stageIncomingReferences(
  body: WorkflowBody,
  name: string,
): ReferenceTarget[] {
  const references: ReferenceTarget[] = [];
  for (const stage of body.stages) {
    if (stage.name === name) continue;
    if (stage.reject_to === name) {
      references.push({
        label: `${stage.name} 的 reject_to（reject 时进入的 stage）`,
        selection: { kind: 'stage', stage: stage.name },
      });
    }
    if (stage.retry_to === name) {
      references.push({
        label: `${stage.name} 的 retry_to（retry 时进入的 stage）`,
        selection: { kind: 'stage', stage: stage.name },
      });
    }
    stage.transitions.forEach((transition, index) => {
      if (transition.to === name) {
        references.push({
          label: `${stage.name} 的转移 ${index + 1}`,
          selection: { kind: 'transition', stage: stage.name, index },
        });
      }
    });
  }
  return references;
}

/** Whether `active_actors('<name>')` starts at `index`. */
function readsRoleAt(source: string, index: number, name: string): boolean {
  let cursor = skipScriptTrivia(source, index);
  if (source[cursor] !== '(') return false;
  cursor = skipScriptTrivia(source, cursor + 1);
  if (source[cursor] !== "'") return false;
  const end = skipScriptString(source, cursor);
  if (source[end - 1] !== "'") return false;
  // Role names are plain identifiers, so a literal naming one needs no escapes.
  if (source.slice(cursor + 1, end - 1) !== name) return false;
  cursor = skipScriptTrivia(source, end);
  return source[cursor] === ')';
}

/**
 * Whether a script asks for a role by name, `active_actors('<name>')`.
 *
 * Whitespace and `//` comments may sit between any two tokens (RFC 0007 §2.1), so this scans
 * tokens instead of matching one spelling: `active_actors ( 'owner' )` and a call split across
 * lines count, while the same text inside a comment or another string literal does not.
 */
function scriptReadsRole(source: string, name: string): boolean {
  return scanScriptIdents(
    source,
    (ident, end, member) =>
      !member && ident === 'active_actors' && readsRoleAt(source, end, name),
  );
}

/**
 * Clickable references that block deleting a role: a stage's `active_roles`, an operation's
 * `roles`, and scripts that ask for the role by name (`active_actors('<name>')` in an operation
 * action, an event action, or a transition's `on` / `action`). This is the only enumeration of
 * role references - `RoleInspector` disables the delete button and lists them, `Editor`'s
 * Delete key refuses on the same list - so a script reference cannot be missed by one of them.
 */
export function roleReferenceTargets(
  body: WorkflowBody,
  name: string,
): ReferenceTarget[] {
  const references: ReferenceTarget[] = [];
  for (const stage of body.stages) {
    if (stage.active_roles.includes(name)) {
      references.push({
        label: `${stage.name} 的 active_roles`,
        selection: { kind: 'stage', stage: stage.name },
      });
    }
    stage.operations.forEach((operation, index) => {
      if (operation.roles.includes(name)) {
        references.push({
          label: `${stage.name} 的操作 ${operation.name}`,
          selection: { kind: 'operation', stage: stage.name, index },
        });
      }
      if (scriptReadsRole(operation.action, name)) {
        references.push({
          label: `${stage.name} 的操作 ${operation.name} 的 action`,
          selection: { kind: 'operation', stage: stage.name, index },
        });
      }
    });
    stage.events.forEach((event, index) => {
      if (scriptReadsRole(event.action, name)) {
        references.push({
          label: `${stage.name} 的事件 ${event.event} 的 action`,
          selection: { kind: 'event', stage: stage.name, index },
        });
      }
    });
    stage.transitions.forEach((transition, index) => {
      if (
        scriptReadsRole(transition.on, name) ||
        scriptReadsRole(transition.action, name)
      ) {
        references.push({
          label: `${stage.name} 的转移 ${index + 1}`,
          selection: { kind: 'transition', stage: stage.name, index },
        });
      }
    });
  }
  return references;
}

export interface ApprovalPattern {
  variable: string;
  role: string;
  operation: string;
  target: string;
}

/**
 * Recognizes the RFC 0006 "all actors of a role approve" template. The label
 * is derived; editing any generated object can stop the match and the row
 * falls back to its raw expression.
 */
export function approvalPattern(
  stage: WorkflowStage,
  transition: TransitionSpec,
): ApprovalPattern | null {
  const match =
    /^\s*([a-z][a-z0-9_]*)\s*⊇\s*active_actors\('([a-z][a-z0-9_]*)'\)\s*$/.exec(
      transition.on,
    );
  if (!match) return null;
  const [, variable, role] = match;
  const spec = stage.vars[variable];
  if (!spec || spec.type !== 'actor_set') return null;
  const operation = stage.operations.find(
    (candidate) =>
      candidate.roles.length === 1 &&
      candidate.roles[0] === role &&
      candidate.action.trim() === `add event.actor to ${variable}`,
  );
  if (!operation) return null;
  return {
    variable,
    role,
    operation: operation.name,
    target: transition.to,
  };
}

function uniqueName(used: Set<string>, base: string): string {
  if (!used.has(base)) return base;
  for (let index = 2; ; index += 1) {
    const candidate = `${base}_${index}`;
    if (!used.has(candidate)) return candidate;
  }
}

function uniqueDisplayName(used: Set<string>, base: string): string {
  if (!used.has(base)) return base;
  for (let index = 2; ; index += 1) {
    const candidate = `${base} ${index}`;
    if (!used.has(candidate)) return candidate;
  }
}

export interface ApprovalTemplateInput {
  role: string;
  operation: string;
  target: string;
}

export interface ApprovalTemplateResult {
  body: WorkflowBody;
  variable: string;
  variableDisplayName: string;
  operation: string;
  transition: number;
}

/**
 * Generates the three ordinary AST objects described by RFC 0006 §7.5. There
 * is no template object in the definition; all three are editable afterwards.
 */
export function applyApprovalTemplate(
  body: WorkflowBody,
  stageName: string,
  input: ApprovalTemplateInput,
): ApprovalTemplateResult | null {
  const stage = findStage(body, stageName);
  if (!stage) return null;
  if (!stage.active_roles.includes(input.role)) {
    throw new Error('所选角色不在该 stage 的 active roles 中。');
  }
  // The target is written straight into `transition.to`, and a `to` naming an undeclared stage is
  // a publish error (`unknown_transition_stage`) that `deriveEdges` does not even draw (`model.ts`
  // returns before creating the edge). The form keeps the select on a valid target, but the guard
  // for every caller belongs here, next to the same rule for the role.
  if (input.target !== ENDED_STAGE && !findStage(body, input.target)) {
    throw new Error(`目标 ${input.target} 不是已声明的 stage。`);
  }
  // The generated variable is a stage variable, so only the names it can collide with count:
  // task variables (a stage variable may not shadow one) and this stage's own variables. Two
  // stages may each carry their own `approved`, so collecting every stage's names here handed
  // the second stage an `approved_2` for no reason - and scripts written against `approved`
  // then read an unknown variable there.
  const varUsed = new Set([
    ...Object.keys(body.vars),
    ...Object.keys(stage.vars),
  ]);
  const variable = uniqueName(varUsed, 'approved');
  const displayUsed = new Set(
    Object.values(stage.vars).map((spec) => spec.display_name),
  );
  const variableDisplayName = uniqueDisplayName(displayUsed, '已批准');
  const operationUsed = new Set(stage.operations.map((item) => item.name));
  // The name is what the author typed in the template form, so this create path is held to the
  // same rule as the rename path: a Chinese label or a platform command name (`retry`,
  // `abandon`, ...) would otherwise be written into the AST here and only be reported at publish
  // (`invalid_operation` / `reserved_operation`), with the new transition selected and no field
  // showing why. The form checks it too, so this is the guard for every caller.
  const requestedOperation =
    input.operation.trim() === '' ? 'review_approved' : input.operation.trim();
  const operationProblem = operationNameProblem(requestedOperation);
  if (operationProblem) throw new Error(operationProblem);
  const operation = uniqueName(operationUsed, requestedOperation);
  const transition = stage.transitions.length;

  const next = updateStage(body, stageName, (value) => {
    value.vars[variable] = {
      type: 'actor_set',
      display_name: variableDisplayName,
    };
    value.operations.push({
      name: operation,
      display_name: '批准',
      description: `审核并批准；所有 ${input.role} 确认后进入 ${
        input.target === ENDED_STAGE ? '结束' : input.target
      }。`,
      roles: [input.role],
      action: `add event.actor to ${variable}`,
    });
    value.transitions.push({
      on: `${variable} ⊇ active_actors('${input.role}')`,
      action: '',
      to: input.target,
    });
  });
  return {
    body: next,
    variable,
    variableDisplayName,
    operation,
    transition,
  };
}

