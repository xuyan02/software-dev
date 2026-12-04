import type {
  CreatedEffect,
  EventKind,
  InitialValue,
  OperationSpec,
  RoleKind,
  RoleSpec,
  TransitionSpec,
  VarSpec,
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

/** One sentence for `duplicate_operation`, shared by the rename path and a stored value. */
export const DUPLICATE_OPERATION_PROBLEM =
  '同一 stage 内操作 name 不能重复（发布校验会以 duplicate_operation 拒绝）。';

/**
 * The name rules of an operation *row*: `operationNameProblem` plus the uniqueness within its
 * stage (`duplicate_operation`).
 *
 * The rename path and the stored value both use this, so an operation the draft already
 * declares twice is marked in place where the validation panel focuses it - before this, a name
 * that is fine on its own (`approve`) looked normal while publish refused the stage, and the
 * rename path was the only place that knew about the collision.
 * `current` is the index of the row the value belongs to: `validate.rs` reports
 * `duplicate_operation` on the declaration that repeats an earlier one, so a stored value is a
 * duplicate only when an *earlier* row carries the name, while a rename candidate (`current`
 * omitted) is one as soon as any other row does.
 *
 * The approval template keeps `operationNameProblem`: it resolves a collision itself
 * (`applyApprovalTemplate` appends a suffix), so a name already in use is not an error there.
 */
export function operationNameInStageProblem(
  stage: WorkflowStage,
  candidate: string,
  current?: number,
): string | null {
  const problem = operationNameProblem(candidate);
  if (problem) return problem;
  const carriers = stage.operations
    .map((operation, index) => (operation.name === candidate ? index : -1))
    .filter((index) => index >= 0 && index !== current);
  if (carriers.some((index) => current === undefined || index < current)) {
    return DUPLICATE_OPERATION_PROBLEM;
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

/** Error text for a role name that is not a `key` (`name` in the draft). */
export const ROLE_NAME_HINT =
  '角色 name 必须以小写字母开头，只能包含小写字母、数字和下划线。';

/**
 * Why a role name cannot be used, or `null` when it can.
 *
 * The role panel's create path and the inspector's rename path both call this, so the rule
 * publish enforces (`duplicate_role_name` and the shape of a `key`) is written once instead of
 * once per entry point. `current` is the name the row already has: renaming a role to itself is
 * not a duplicate.
 */
export function roleNameProblem(
  body: WorkflowBody,
  candidate: string,
  current?: string,
): string | null {
  if (!isKey(candidate)) return ROLE_NAME_HINT;
  if (candidate === current) return null;
  if (body.roles.some((role) => role.name === candidate)) {
    return `角色 ${candidate} 已存在。`;
  }
  return null;
}

/**
 * Why a role `assignment` cannot be used, or `null` when it can.
 *
 * Both the create path and the rename path answer from here; `ASSIGNMENT_HINT` is the sentence
 * they show, so the text and the rule can no longer drift apart.
 */
export function assignmentProblem(value: string): string | null {
  return isKey(value) ? null : ASSIGNMENT_HINT;
}

/**
 * The position of the stage a name addresses: its first declaration, or `-1` when no stage
 * carries the name.
 *
 * A name is not a unique key. Every reference in the definition (`initial_stage`, a transition's
 * `to`, `reject_to`, `retry_to`) and every name-keyed thing around the editor (canvas positions,
 * layout, `Selection`) addresses a stage by its name, while `PUT .../draft` only checks the
 * structure - so a draft can declare one name twice (`validate.rs` reports
 * `duplicate_stage_name` and refuses to publish it). Until the author fixes that, the editor
 * resolves the ambiguity in exactly one place, here: the first declaration is the stage a name
 * addresses. Every stage-level write path (`updateStage`, `renameStage`, `removeStage`, the
 * `add...` helpers) goes through it, so no edit, rename or delete can reach a second copy, and
 * `findStage` / `stageCopies` let the panel show the copies nothing addresses.
 */
export function stageIndex(body: WorkflowBody, name: string): number {
  return body.stages.findIndex((stage) => stage.name === name);
}

/** How many declarations of one name the draft carries (`duplicate_stage_name`). */
export function stageCopies(body: WorkflowBody, name: string): number {
  return body.stages.reduce(
    (count, stage) => (stage.name === name ? count + 1 : count),
    0,
  );
}

/**
 * The stages that have an identity on the canvas and in the stage list: one per name, the one
 * that name addresses (`stageIndex`).
 *
 * A canvas node, its stored position and a `Selection` are all keyed by the stage name, so a
 * draft that declares a name twice produced two nodes with the same id (and the same position) as
 * well as two rows that select the same stage. The copies nothing addresses are listed by the
 * stage inspector, which is also where they can be removed (`removeStageCopies`).
 */
export function declaredStages(body: WorkflowBody): WorkflowStage[] {
  const seen = new Set<string>();
  return body.stages.filter((stage) => {
    if (seen.has(stage.name)) return false;
    seen.add(stage.name);
    return true;
  });
}

/** The stage a name addresses: the first declaration (`stageIndex`). */
export function findStage(
  body: WorkflowBody,
  name: string,
): WorkflowStage | undefined {
  const at = stageIndex(body, name);
  return at < 0 ? undefined : body.stages[at];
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

/** One name in a stage's `active_roles` that publish refuses (`activeRoleProblems`). */
export interface ActiveRoleProblem {
  name: string;
  /** How many entries of `active_roles` carry the name. */
  count: number;
  /** No role declares the name (`unknown_role`). */
  unknown: boolean;
  /** The name is listed more than once (`duplicate_active_role`). */
  repeated: boolean;
}

/**
 * What `validate.rs` refuses about a stage's `active_roles`, one entry per name.
 *
 * The validator reports per occurrence: a name no role declares (`unknown_role`) is reported
 * once per position, and a name listed twice gets `duplicate_active_role` for the repeating
 * entry - so one name can carry both codes. The stage panel lists names, not positions: it
 * renders one chip with one removal per name, so the occurrences are grouped here. Rendering the
 * raw list produced two chips with the same React key for `["ghost", "ghost"]`, both labelled
 * "unknown role", whose `×` removed every occurrence - one field, two entries, the same action.
 *
 * `count` is how many entries the name occupies; a chip for an unknown name clears all of them,
 * which is why `duplicate_active_role` does not need a second chip of its own.
 */
export function activeRoleProblems(
  stage: WorkflowStage,
  roles: RoleSpec[],
): ActiveRoleProblem[] {
  const declared = new Set(roles.map((role) => role.name));
  const problems = new Map<string, ActiveRoleProblem>();
  for (const name of stage.active_roles) {
    const problem = problems.get(name);
    if (problem) {
      problem.count += 1;
      problem.repeated = true;
      continue;
    }
    problems.set(name, {
      name,
      count: 1,
      unknown: !declared.has(name),
      repeated: false,
    });
  }
  return [...problems.values()].filter(
    (problem) => problem.unknown || problem.repeated,
  );
}

/**
 * The names of a stage's `active_roles`, each once, in the order the draft lists them.
 *
 * `active_roles` may list one name twice (`duplicate_active_role`): the panel shows one removal
 * per name (`activeRoleProblems`) because the field has one entry point per name, and its selects
 * offer names, not positions - a repeated name would be two options with the same `value` and the
 * same React key, i.e. one choice shown twice.
 */
export function activeRoleNames(stage: WorkflowStage): string[] {
  return [...new Set(stage.active_roles)];
}

/**
 * Applies an edit to the one stage a name addresses (`stageIndex`).
 *
 * It used to map over every stage carrying the name, so in a draft that declares the name twice
 * one edit (`active_roles`, `reject_to`, a variable, a row) silently landed in both copies.
 */
export function updateStage(
  body: WorkflowBody,
  name: string,
  update: (stage: WorkflowStage) => void,
): WorkflowBody {
  const at = stageIndex(body, name);
  if (at < 0) return body;
  const copy = structuredClone(body.stages[at]);
  update(copy);
  const stages = [...body.stages];
  stages[at] = copy;
  return { ...body, stages };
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
 * Renames the stage a name addresses (`stageIndex`) and the references to it: `initial_stage`,
 * transition targets and the per-stage `reject_to` / `retry_to` references.
 *
 * Only that one declaration is renamed - mapping over every stage carrying the name renamed the
 * duplicate as well, so a draft with `duplicate_stage_name` could never be repaired by renaming
 * one copy. The references are rewritten only when the old name disappears: a draft that still
 * declares it elsewhere keeps it, so a reference naming it is not ambiguous and must not be
 * redirected to the renamed copy.
 */
export function renameStage(
  body: WorkflowBody,
  from: string,
  to: string,
): WorkflowBody {
  const at = stageIndex(body, from);
  if (at < 0) return body;
  const stillDeclared = stageCopies(body, from) > 1;
  return {
    ...body,
    initial_stage:
      !stillDeclared && body.initial_stage === from ? to : body.initial_stage,
    stages: body.stages.map((stage, index) => {
      const copy = structuredClone(stage);
      if (index === at) copy.name = to;
      if (stillDeclared) return copy;
      if (copy.reject_to === from) copy.reject_to = to;
      if (copy.retry_to === from) copy.retry_to = to;
      for (const transition of copy.transitions) {
        if (transition.to === from) transition.to = to;
      }
      return copy;
    }),
  };
}

/**
 * Removes the stage a name addresses (`stageIndex`) and nothing else.
 *
 * Deleting by name (`stages.filter((item) => item.name !== name)`) took every copy of the name
 * with it, so the confirmation counted one stage's rows while two disappeared.
 */
export function removeStage(body: WorkflowBody, name: string): WorkflowBody {
  const at = stageIndex(body, name);
  if (at < 0) return body;
  const stillDeclared = stageCopies(body, name) > 1;
  return {
    ...body,
    // A remaining copy still answers to the name, so `initial_stage` keeps pointing at it.
    initial_stage:
      !stillDeclared && body.initial_stage === name ? null : body.initial_stage,
    stages: body.stages.filter((_, index) => index !== at),
  };
}

/**
 * Removes the copies of a duplicate stage name that nothing addresses, keeping the first
 * declaration (`stageIndex`). This is the repair path for `duplicate_stage_name`: the canvas,
 * the layout and the inspector all address the first declaration, so the other copies are
 * unreachable content the author has to be told about and can clear here.
 */
export function removeStageCopies(body: WorkflowBody, name: string): WorkflowBody {
  const at = stageIndex(body, name);
  if (at < 0) return body;
  return {
    ...body,
    stages: body.stages.filter(
      (stage, index) => index === at || stage.name !== name,
    ),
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
  // One edge per name, not per declaration: a draft can declare a name twice, and an edge, a
  // node and a `Selection` all address a stage by its name - `id: 't:<stage>:<index>'` and
  // `{kind:'transition', stage, index}` would collide with the copy's edge, while the canvas
  // only draws the declaration the name addresses (`declaredStages`).
  const declared = declaredStages(body);
  const groups = new Map<string, number>();
  for (const stage of declared) {
    stage.transitions.forEach((transition) => {
      const key = `${stage.name}\u0000${transition.to}`;
      groups.set(key, (groups.get(key) ?? 0) + 1);
    });
  }
  const seen = new Map<string, number>();
  for (const stage of declared) {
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

/** `MAX_TITLE_TEMPLATE_LEN` in `crates/domain/src/task/definition/title.rs`. */
export const MAX_TITLE_TEMPLATE_LEN = 500;

/** `MAX_GENERATED_TITLE_LEN` in `crates/domain/src/task/definition/title.rs`. */
export const MAX_GENERATED_TITLE_LEN = 200;

/** `MAX_TITLE_COUNT_OFFSET` in `crates/domain/src/task/definition/title.rs`. */
export const MAX_TITLE_COUNT_OFFSET = 1000;

/** The characters `TitleTemplate::parse` counts (`chars().count()`), not UTF-16 units. */
export function titleSourceLength(segments: TitleSegment[]): number {
  return [...serializeTitle(segments)].length;
}

/**
 * `text` cut to the longest prefix the serialized template can still carry.
 *
 * The parser refuses a template longer than `MAX_TITLE_TEMPLATE_LEN` while deserializing the
 * body, so an over-long template is not a publish error the panel could report - the save
 * request itself fails and every other field's result is lost with it. The text segment is the
 * only place the source can grow, hence the budget: the other segments are serialized as they
 * are, and the braces in `text` cost two characters each (`{{` / `}}`), which is also how the
 * server counts the source. Truncating at the limit is the same deal `maxLength` gives an input.
 */
export function titleTextWithinBudget(
  segments: TitleSegment[],
  index: number,
  text: string,
): string {
  const rest = segments.map((segment, position) =>
    position === index ? { kind: 'text' as const, text: '' } : segment,
  );
  let room = MAX_TITLE_TEMPLATE_LEN - titleSourceLength(rest);
  let kept = '';
  for (const character of text) {
    const cost = character === '{' || character === '}' ? 2 : 1;
    if (cost > room) break;
    room -= cost;
    kept += character;
  }
  return kept;
}

/**
 * Why `workflow` cannot be written into the count segment at `index`, or `null`.
 *
 * `serializeTitle` puts the id into the template verbatim, and `TitleTemplate::parse` decides
 * whether that template can be stored at all: `parse_count` requires the id to be a key
 * (`is_valid_key`) and the whole source to stay inside `MAX_TITLE_TEMPLATE_LEN`. An id that
 * breaks either rule does not fail the save with a field named - it makes the template
 * unparseable, i.e. the raw fallback of the editor and a 422 at the request boundary - so the
 * field keeps the id that is still storable and says why the new one is not, the way the offset
 * field holds the last integer at `MAX_TITLE_COUNT_OFFSET` (`titleCountOffsetProblem`). The text
 * segment's budget (`titleTextWithinBudget`) is the same rule applied to the only segment whose
 * value can be cut; a count segment cannot.
 */
export function titleCountIdProblem(
  segments: TitleSegment[],
  index: number,
  workflow: string,
): string | null {
  if (workflow === '') {
    return '计数必须填写流程 id：空 id 的 {count_children(...)} 不是服务端解析器接受的模板，这份草稿无法保存。';
  }
  if (!isKey(workflow)) {
    return `流程 id ${workflow} 写不进模板：必须以小写字母开头，只能包含小写字母、数字和下划线（服务端解析器的 count_children 规则），这份草稿无法保存。`;
  }
  const next: TitleSegment[] = segments.map((segment, position) =>
    position === index && segment.kind === 'count'
      ? { ...segment, workflow }
      : segment,
  );
  const length = titleSourceLength(next);
  if (length > MAX_TITLE_TEMPLATE_LEN) {
    return `流程 id 太长：这一段写成模板是 ${length} 个字符，超过上限 ${MAX_TITLE_TEMPLATE_LEN}，服务端解析器在请求边界会拒绝这份草稿。`;
  }
  return null;
}

/**
 * Why `raw` cannot be written as the offset of the count segment at `index`, or `null`.
 *
 * The offset is the other half of the same `{count_children('...') + N}` source: `parse_count`
 * reads it with `i64::from_str`, i.e. a run of digits in `0..=MAX_TITLE_COUNT_OFFSET`, and
 * `serializeTitle` writes the field's value into the template verbatim. An offset the parser
 * refuses therefore makes the whole body unparseable, which is a 422 at the request boundary
 * and no field named - `<input type="number">` also accepts `1.5`, `1e3`, `-5` and a cleared
 * field. So this field holds the last offset the parser accepts and names the reason for the
 * refused one, the way the count id field does (`titleCountIdProblem`); clamping the range
 * alone was not enough because a non-integer value is in range and still unparseable.
 */
export function titleCountOffsetProblem(
  segments: TitleSegment[],
  index: number,
  raw: string,
): string | null {
  const offset = Number(raw);
  if (raw.trim() === '') {
    return `计数偏移不能为空：填 0 到 ${MAX_TITLE_COUNT_OFFSET} 的整数（0 表示不加偏移），服务端解析器只接受整数。`;
  }
  if (!Number.isInteger(offset)) {
    return `计数偏移必须是整数：${raw} 写进 {count_children(...) + N} 后服务端解析器（只读整数）会拒绝整份模板，这份草稿无法保存。`;
  }
  if (offset < 0 || offset > MAX_TITLE_COUNT_OFFSET) {
    return `计数偏移必须在 0 到 ${MAX_TITLE_COUNT_OFFSET} 之间：服务端解析器在请求边界拒绝这个值，这份草稿无法保存。`;
  }
  const next: TitleSegment[] = segments.map((segment, position) =>
    position === index && segment.kind === 'count'
      ? { ...segment, offset }
      : segment,
  );
  const length = titleSourceLength(next);
  if (length > MAX_TITLE_TEMPLATE_LEN) {
    return `计数偏移太长：这一段写成模板是 ${length} 个字符，超过上限 ${MAX_TITLE_TEMPLATE_LEN}，服务端解析器在请求边界会拒绝这份草稿。`;
  }
  return null;
}

/**
 * A value a count segment refused, together with the template it was refused in.
 *
 * The refused value itself is not written into the draft (`titleCountIdProblem` /
 * `titleCountOffsetProblem` keep the last storable one), so the reason has to be held outside the
 * template - and it belongs to that one template. Two entry effects can carry the same id or
 * offset at the same segment index without either of them having been edited, so the value alone
 * cannot be the identity: `template` + `index` is, and `field` says which of the segment's two
 * inputs refused it.
 */
export type RefusedTitleSegment = {
  /** The template source the value was refused in. */
  template: string;
  field: 'id' | 'offset';
  index: number;
  reason: string;
};

/**
 * Why the `field` of the count segment at `index` carries a reason, or `null`.
 *
 * Only the segment the refusal happened in shows it: the same template source and the same
 * segment index, which is what `refused.template` and `refused.index` pin. A different template -
 * another entry effect, or this one after an undo - may have the very same value there and never
 * received the input, so neither the value nor the segment alone is enough to make the reason
 * follow.
 */
export function refusedTitleSegment(
  refused: RefusedTitleSegment | null,
  template: string,
  index: number,
  field: RefusedTitleSegment['field'],
): string | null {
  if (refused === null || refused.template !== template || refused.index !== index) {
    return null;
  }
  return refused.field === field ? refused.reason : null;
}

/**
 * Why a title template cannot be saved, or cannot render, or `null`.
 *
 * Two different limits live in one string, and neither of them is a field of its own:
 * `MAX_TITLE_TEMPLATE_LEN` and `MAX_TITLE_COUNT_OFFSET` are enforced by `TitleTemplate::parse`,
 * i.e. at the request boundary, so publish validation never reports them (the body cannot be
 * deserialized in the first place); the empty and over-long rendered title are reported by
 * publish (`empty_title` / `title_too_long` for the part the template already decides) and
 * refused by the renderer at every stage entry. The editor shows this on the template itself
 * instead of leaving the author with `保存失败：Unprocessable Entity`.
 */
export function titleTemplateProblem(raw: string): string | null {
  const segments = parseTitle(raw);
  if (!segments) return null;
  if ([...raw].length > MAX_TITLE_TEMPLATE_LEN) {
    return `标题模板最多 ${MAX_TITLE_TEMPLATE_LEN} 个字符（当前 ${[...raw].length} 个）：服务端解析器在请求边界拒绝超限模板，这份草稿无法保存。`;
  }
  if (
    segments.some(
      (segment) => segment.kind === 'count' && segment.offset > MAX_TITLE_COUNT_OFFSET,
    )
  ) {
    return `计数偏移最大 ${MAX_TITLE_COUNT_OFFSET}：服务端解析器在请求边界拒绝更大的值，这份草稿无法保存。`;
  }
  const text = segments
    .filter((segment) => segment.kind === 'text')
    .map((segment) => (segment.kind === 'text' ? segment.text : ''))
    .join('');
  const rendered = segments.some((segment) => segment.kind !== 'text');
  if (!rendered && text.trim() === '') {
    return '模板渲染出的标题为空：发布校验会以 empty_title 拒绝，运行期每次进入该 stage 也会失败。加文本、{task.title} 或计数。';
  }
  if ([...text].length > MAX_GENERATED_TITLE_LEN) {
    return `模板里的固定文本已有 ${[...text].length} 个字符，超过生成标题上限 ${MAX_GENERATED_TITLE_LEN}：发布校验会以 title_too_long 拒绝。`;
  }
  return null;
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
 * Script references to a variable. Stage variables are only visible inside their own stage; task
 * variables are visible everywhere.
 *
 * A stage variable also belongs to the declaration that holds it. A draft can declare one stage
 * name twice (`duplicate_stage_name`), and the scripts of a copy read that copy's own variable -
 * where it is missing they already fail on publish, or fall back to a task variable of the same
 * name - so deleting the addressed declaration's stage variable does not break them. Only the
 * declaration the name addresses (`stageIndex`) is scanned: enumerating every declaration of the
 * name reported the copy's fields under the addressed one's label (`review 的转移 1 的 on`), so
 * `VariablesEditor`'s delete confirmation listed one row twice and named a field the panel does
 * not show.
 *
 * A task variable is visible to every declaration, so the scripts of copies are scanned too -
 * their reads break when it is deleted. The rows of a copy exist nowhere the panel shows, so
 * their label carries the declaration ordinal ("review 的第 2 份同名声明的转移 1 的 on"), the
 * wording `stageIncomingReferences` uses for the same rows.
 */
export function variableReferences(
  body: WorkflowBody,
  name: string,
  stageName?: string,
): string[] {
  const references: string[] = [];
  body.stages.forEach((stage, at) => {
    if (stageName !== undefined && at !== stageIndex(body, stageName)) return;
    // A reference to a row is named after its stage; a copy's rows exist nowhere the panel shows,
    // so the wording carries the declaration ordinal and reads "第 N 份同名声明的…" (the spacing
    // rule: Latin text is set off from Chinese, a Chinese phrase follows "的" directly).
    const owner =
      at === stageIndex(body, stage.name)
        ? `${stage.name} 的`
        : `${stage.name} 的第 ${declarationOrdinal(body, at)} 份同名声明的`;
    stage.operations.forEach((operation, index) => {
      if (scriptUsesVariable(operation.action, name)) {
        references.push(
          `${owner}操作 ${operation.name || index + 1} 的 action`,
        );
      }
    });
    stage.events.forEach((event, index) => {
      if (scriptUsesVariable(event.action, name)) {
        references.push(
          `${owner}事件 ${event.event}（第 ${index + 1} 个）的 action`,
        );
      }
    });
    stage.transitions.forEach((transition, index) => {
      if (scriptUsesVariable(transition.on, name)) {
        references.push(`${owner}转移 ${index + 1} 的 on`);
      }
      if (scriptUsesVariable(transition.action, name)) {
        references.push(`${owner}转移 ${index + 1} 的 action`);
      }
    });
  });
  return references;
}

/**
 * One reason a stage or a role cannot be deleted, and where it can be removed.
 *
 * Two shapes, because the reference sits in one of two kinds of place:
 *
 * - `field`: in a field of an object a `Selection` addresses, so the item opens it.
 * - `declaration`: in a stage declaration nothing addresses - a copy of a name the canvas, the
 *   layout and the whole inspector leave alone (`declaredStages`). No `Selection` reaches those
 *   rows, so the item carries the stage instead of a selection: it names the declaration it is in
 *   and points at the stage whose panel clears it (`removeStageCopies`, the "同名声明 ×N" notice).
 *   It is not a link, because opening the addressed declaration of that name would open another
 *   object under the label of this one - the trap the previous enumeration was avoiding by
 *   leaving these references out altogether (and by that, letting the guard be bypassed).
 */
export type ReferenceTarget =
  | { kind: 'field'; label: string; selection: Selection }
  | { kind: 'declaration'; label: string; stage: string };

/** Which declaration of its name `body.stages[at]` is, counting from 1 (`stageIndex`). */
function declarationOrdinal(body: WorkflowBody, at: number): number {
  const { name } = body.stages[at];
  let ordinal = 0;
  for (let index = 0; index <= at; index += 1) {
    if (body.stages[index].name === name) ordinal += 1;
  }
  return ordinal;
}

/**
 * The reference an item reports: `what` is the field inside `body.stages[at]` (e.g. `转移 1`), and
 * `selection` is where that field is edited - meaningless, and not used, when the declaration is a
 * copy.
 */
function referenceTarget(
  body: WorkflowBody,
  at: number,
  what: string,
  selection: Selection,
): ReferenceTarget {
  const stage = body.stages[at];
  // The project's spacing rule: Latin text is set off from Chinese, a Chinese word follows "的".
  const gap = /^[a-z]/i.test(what) ? ' ' : '';
  if (stageIndex(body, stage.name) === at) {
    return { kind: 'field', label: `${stage.name} 的${gap}${what}`, selection };
  }
  return {
    kind: 'declaration',
    label: `${stage.name} 的第 ${declarationOrdinal(body, at)} 份同名声明的${gap}${what}`,
    stage: stage.name,
  };
}

/**
 * The label a delete guard gives to a field of the copy at `at` - the `kind: 'declaration'`
 * wording (`referenceTarget`), which is what `stageIncomingReferences` / `roleReferenceTargets`
 * print.
 *
 * A copy's rows are in no `Selection`, so the selection `referenceTarget` wants is never used for
 * one; callers of this helper pass copies only (`stageCopySummary`), never the addressed
 * declaration.
 */
function declarationLabel(
  body: WorkflowBody,
  at: number,
  what: string,
): string {
  const { name } = body.stages[at];
  return referenceTarget(body, at, what, { kind: 'stage', stage: name }).label;
}

/**
 * References that block deleting a stage: another declaration's `transition.to`, or another
 * declaration's `reject_to` / `retry_to`.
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
 *
 * Every declaration is enumerated (`body.stages`, not `declaredStages`), copies included: a copy
 * of a name is not dead content, it is content that becomes reachable. `PUT .../draft` only
 * checks the structure, so a draft can carry the second declaration of a name; `renameStage` of
 * the addressed one keeps the references under the old name while a copy still declares it, and
 * `removeStage` removes the addressed one and nothing else - in both cases the copy is the
 * declaration the name addresses from then on, and its `transition.to` / `reject_to` / `retry_to`
 * are live. Leaving the copy out of this list let the author delete a stage that was already
 * pointed at by that copy, and the dangling target only surfaced later as
 * `unknown_transition_stage` / `unknown_reject_stage` on publish - a reference the guard had
 * silently let through, for a delete that looked unreferenced.
 *
 * A copy's references are `kind: 'declaration'` (see `ReferenceTarget`): they block the delete,
 * and the item names the stage whose panel clears the copy (`removeStageCopies`, §13.2) instead of
 * opening the addressed declaration, which is a different object.
 */
export function stageIncomingReferences(
  body: WorkflowBody,
  name: string,
): ReferenceTarget[] {
  const references: ReferenceTarget[] = [];
  body.stages.forEach((stage, at) => {
    if (stage.name === name) return;
    if (stage.reject_to === name) {
      references.push(
        referenceTarget(body, at, 'reject_to（reject 时进入的 stage）', {
          kind: 'stage',
          stage: stage.name,
        }),
      );
    }
    if (stage.retry_to === name) {
      references.push(
        referenceTarget(body, at, 'retry_to（retry 时进入的 stage）', {
          kind: 'stage',
          stage: stage.name,
        }),
      );
    }
    stage.transitions.forEach((transition, index) => {
      if (transition.to === name) {
        references.push(
          referenceTarget(body, at, `转移 ${index + 1}`, {
            kind: 'transition',
            stage: stage.name,
            index,
          }),
        );
      }
    });
  });
  return references;
}

/**
 * The role name `active_actors('<name>')` asks for, when the call starts at `index`; `null` when
 * the tokens there are not such a call.
 */
function roleReadAt(source: string, index: number): string | null {
  let cursor = skipScriptTrivia(source, index);
  if (source[cursor] !== '(') return null;
  cursor = skipScriptTrivia(source, cursor + 1);
  if (source[cursor] !== "'") return null;
  const start = cursor + 1;
  const end = skipScriptString(source, cursor);
  if (source[end - 1] !== "'") return null;
  cursor = skipScriptTrivia(source, end);
  if (source[cursor] !== ')') return null;
  // Role names are plain identifiers, so a literal naming one needs no escapes.
  return source.slice(start, end - 1);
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
      !member && ident === 'active_actors' && roleReadAt(source, end) === name,
  );
}

/**
 * The role names one script asks for, in order of first appearance (`active_actors('<name>')`,
 * same tokens as `scriptReadsRole`).
 *
 * `scriptReadsRole` answers for one name at a time, so asking it once per declared role scans the
 * same script once per role. A caller that needs every role a script names - the copy summary, for
 * one - collects them in one pass instead.
 */
function rolesReadByScript(source: string): string[] {
  const names: string[] = [];
  scanScriptIdents(source, (ident, end, member) => {
    if (member || ident !== 'active_actors') return false;
    const role = roleReadAt(source, end);
    if (role !== null && !names.includes(role)) names.push(role);
    return false;
  });
  return names;
}

/**
 * References that block deleting a role: a stage's `active_roles`, an operation's `roles`, and
 * scripts that ask for the role by name (`active_actors('<name>')` in an operation action, an
 * event action, or a transition's `on` / `action`). This is the only enumeration of role
 * references - `RoleInspector` disables the delete button and lists them, `Editor`'s Delete key
 * refuses on the same list - so a script reference cannot be missed by one of them.
 *
 * Every declaration is enumerated (`body.stages`), copies included, for the reason
 * `stageIncomingReferences` states: a copy of a stage name becomes the declaration the name
 * addresses once the addressed one is renamed (`renameStage`) or deleted (`removeStage`), so the
 * role its `active_roles` / `operation.roles` / scripts name is live content. Leaving it out let
 * the author delete the role and read `unknown_role` on publish later, with no step in between
 * that showed the reference. A copy's items are `kind: 'declaration'` (see `ReferenceTarget`):
 * they block the delete and point at the stage whose panel clears the copy.
 */
export function roleReferenceTargets(
  body: WorkflowBody,
  name: string,
): ReferenceTarget[] {
  const references: ReferenceTarget[] = [];
  body.stages.forEach((stage, at) => {
    if (stage.active_roles.includes(name)) {
      references.push(
        referenceTarget(body, at, 'active_roles', {
          kind: 'stage',
          stage: stage.name,
        }),
      );
    }
    stage.operations.forEach((operation, index) => {
      if (operation.roles.includes(name)) {
        references.push(
          referenceTarget(body, at, `操作 ${operation.name}`, {
            kind: 'operation',
            stage: stage.name,
            index,
          }),
        );
      }
      if (scriptReadsRole(operation.action, name)) {
        references.push(
          referenceTarget(body, at, `操作 ${operation.name} 的 action`, {
            kind: 'operation',
            stage: stage.name,
            index,
          }),
        );
      }
    });
    stage.events.forEach((event, index) => {
      if (scriptReadsRole(event.action, name)) {
        references.push(
          referenceTarget(body, at, `事件 ${event.event} 的 action`, {
            kind: 'event',
            stage: stage.name,
            index,
          }),
        );
      }
    });
    stage.transitions.forEach((transition, index) => {
      if (
        scriptReadsRole(transition.on, name) ||
        scriptReadsRole(transition.action, name)
      ) {
        references.push(
          referenceTarget(body, at, `转移 ${index + 1}`, {
            kind: 'transition',
            stage: stage.name,
            index,
          }),
        );
      }
    });
  });
  return references;
}

/**
 * One delete guard a copy of a stage name holds: which object it keeps from being deleted, and the
 * copy's field that holds it.
 *
 * The label alone cannot identify the row. It is worded for the scope of the blocked object
 * (`roleReferenceTargets` labels every `active_roles` entry of a copy the same way, whatever role
 * it names; `stageIncomingReferences` labels a transition `转移 1` without saying which stage it
 * enters), so aggregating the labels for one report repeated the same text and left the author
 * unable to tell which role or stage the removal frees. `blocked` carries that identity, and it is
 * what the panel prints next to the label.
 */
export interface StageCopyReference {
  /** The stage or role whose delete the reference blocks. */
  blocked: { kind: 'stage' | 'role'; name: string };
  /** The copy's field the reference sits in, worded as the delete guard words it. */
  label: string;
}

/**
 * What clearing the extra declarations of a stage name deletes, and what those declarations hold.
 *
 * `removeStageCopies` is the only repair for `duplicate_stage_name`, and it is also the only way
 * to remove the references a copy contributes to a delete guard (the `kind: 'declaration'` items
 * of `stageIncomingReferences` / `roleReferenceTargets`, see `ReferenceTarget`). Nothing else
 * shows a copy: the canvas, the layout, the stage nav and the whole inspector address the first
 * declaration (`declaredStages`), so a confirmation that only counted declarations asked the
 * author to delete operations, events, transitions, stage variables and `reject_to` / `retry_to`
 * targets they had never seen - and the guard that sent them there is exactly about such a
 * reference.
 *
 * `contents` is one line per extra declaration with every field that disappears with it
 * (`model.ts::stageContents`, the same list the delete-stage confirmation uses, so the two
 * destructive deletes cannot count different fields), `references` are the guard items those
 * declarations hold (so the panel can say which blocked delete this repair clears), and `count` is
 * `stageCopies`.
 */
export interface StageCopySummary {
  /** How many declarations of the name the draft carries (`stageCopies`). */
  count: number;
  /** One line per extra declaration: its ordinal and what removing it deletes. */
  contents: string[];
  /** The references the extra declarations hold, each with what it blocks and where it sits. */
  references: StageCopyReference[];
}

/**
 * One row of a stage's content list for its `reject_to` / `retry_to`, with the target it enters.
 *
 * Both fields are stage references like a transition's `to`, and the guard that sent the author to
 * this notice can be exactly one of them (`stageIncomingReferences` counts them), so a stage that
 * carries only one of them is not "没有内容".
 *
 * A blank value (`""` / whitespace only) is a carried value, not an unset one: `StageTargetField`
 * shows it as the value it is (`""` / `" "`), and publish refuses it (`unknown_reject_stage` /
 * `unknown_retry_stage`, `/docs` 12.5.1) - it is also what the validation error the author
 * followed here about. Worded like the field (`JSON.stringify` of the value), so the list and the
 * select cannot disagree about what is in the draft. Only `null` / `undefined` is unset.
 */
function stageTargetRow(
  label: string,
  target: string | null | undefined,
): string {
  if (target === null || target === undefined) return '';
  if (target.trim() === '') {
    return `${label} → ${JSON.stringify(target)}（空字符串或纯空白）`;
  }
  return `${label} → ${target}`;
}

/**
 * Every field a stage carries, as one list, so both destructive deletes say the same thing.
 *
 * `removeStage` (one declaration) and `removeStageCopies` (the declarations nothing addresses)
 * drop exactly the same fields, so they have to answer "what disappears with it" from one place:
 * the six row counts plus both stage targets, with the target each one enters. Counting only
 * operations / events / created / transitions silently dropped stage variables, active roles and
 * `reject_to` / `retry_to` - a draft whose stage carries only those (API / CLI written, see
 * `/docs` 12.5.1) produced an empty list, so the confirmation did not fire at all and one click
 * deleted all of them with no notice.
 */
export function stageContents(stage: WorkflowStage): string[] {
  const variables = Object.keys(stage.vars).length;
  return [
    stage.operations.length > 0 ? `${stage.operations.length} 个操作` : '',
    stage.events.length > 0 ? `${stage.events.length} 个事件` : '',
    stage.created.length > 0 ? `${stage.created.length} 个进入效果` : '',
    stage.transitions.length > 0 ? `${stage.transitions.length} 条转移` : '',
    variables > 0 ? `${variables} 个 stage 变量` : '',
    stage.active_roles.length > 0
      ? `${stage.active_roles.length} 个 active role`
      : '',
    stageTargetRow('reject_to', stage.reject_to),
    stageTargetRow('retry_to', stage.retry_to),
  ].filter(Boolean);
}

export function stageCopySummary(
  body: WorkflowBody,
  name: string,
): StageCopySummary {
  const addressed = stageIndex(body, name);
  const count = stageCopies(body, name);
  if (addressed < 0 || count < 2) return { count, contents: [], references: [] };
  const declared = new Set(declaredStages(body).map((stage) => stage.name));
  const roles = new Set(body.roles.map((role) => role.name));
  const contents: string[] = [];
  const references: StageCopyReference[] = [];
  const listed = new Set<string>();
  // Two rows that name the same blocked object and the same field are one reference: `active_roles`
  // may list a role twice (`duplicate_active_role`), and the guard reports the occurrence.
  const hold = (blocked: StageCopyReference['blocked'], label: string): void => {
    const key = JSON.stringify([blocked.kind, blocked.name, label]);
    if (listed.has(key)) return;
    listed.add(key);
    references.push({ blocked, label });
  };
  const holdStage = (
    at: number,
    target: string | null | undefined,
    what: string,
  ): void => {
    // `stageIncomingReferences` reports a field only when it names a declared stage, and skips the
    // stage that declares it (`target === name` is a self reference of this copy).
    if (!target || target === name || !declared.has(target)) return;
    hold({ kind: 'stage', name: target }, declarationLabel(body, at, what));
  };
  const holdRole = (at: number, role: string, what: string): void => {
    if (!roles.has(role)) return;
    hold({ kind: 'role', name: role }, declarationLabel(body, at, what));
  };
  body.stages.forEach((stage, at) => {
    if (at === addressed || stage.name !== name) return;
    const rows = stageContents(stage);
    contents.push(
      `第 ${declarationOrdinal(body, at)} 份同名声明：${
        rows.length > 0 ? rows.join('、') : '没有内容'
      }`,
    );
    // The stage references the copy holds: `stageIncomingReferences` reaches these three fields of
    // every declaration, and the label is `referenceTarget`'s, so one report cannot word a field
    // two ways.
    holdStage(at, stage.reject_to, 'reject_to（reject 时进入的 stage）');
    holdStage(at, stage.retry_to, 'retry_to（retry 时进入的 stage）');
    stage.transitions.forEach((transition, index) => {
      holdStage(at, transition.to, `转移 ${index + 1}`);
    });
    // The role references: `roleReferenceTargets` reaches the same four places (`active_roles`,
    // `operation.roles`, an operation / event script, a transition's `on` / `action`). The roles
    // scanned are the copy's own scripts, so each script is read once instead of once per declared
    // role.
    stage.active_roles.forEach((role) => holdRole(at, role, 'active_roles'));
    stage.operations.forEach((operation) => {
      operation.roles.forEach((role) =>
        holdRole(at, role, `操作 ${operation.name}`),
      );
      rolesReadByScript(operation.action).forEach((role) => {
        holdRole(at, role, `操作 ${operation.name} 的 action`);
      });
    });
    stage.events.forEach((event) => {
      rolesReadByScript(event.action).forEach((role) => {
        holdRole(at, role, `事件 ${event.event} 的 action`);
      });
    });
    stage.transitions.forEach((transition, index) => {
      // One row per transition, whether `on` or `action` (or both) names the role - the shape
      // `roleReferenceTargets` reports.
      const read = new Set([
        ...rolesReadByScript(transition.on),
        ...rolesReadByScript(transition.action),
      ]);
      read.forEach((role) => holdRole(at, role, `转移 ${index + 1}`));
    });
  });
  return { count, contents, references };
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


/** The declared type of an `initial` value as it was written (the AST keeps the JSON literal). */
function initialKind(initial: InitialValue): string {
  if (typeof initial === 'boolean') return 'bool';
  if (typeof initial === 'number') return 'int';
  return 'string';
}

/**
 * Why a declared `initial` cannot be kept, or `null` when it matches the type.
 *
 * This mirrors the publish rule `initial_variable_type` (`stages[i].vars.<name>.initial`). It
 * lives next to the other rule mirrors (`variableNameProblem`, `displayNameProblem`) instead of
 * in the variable editor: the panel renders the answer, it does not own the rule, and two write
 * paths (`VariablesEditor` and `StageInspector`'s var rows) ask the same helper.
 */
export function initialMismatch(spec: VarSpec): string | null {
  if (spec.initial === undefined) return null;
  const kind = initialKind(spec.initial);
  const value = JSON.stringify(spec.initial);
  if (spec.type === 'actor_set') {
    return `actor_set 变量不能声明初始值（initial: ${value}）`;
  }
  if (kind !== spec.type) {
    return `初始值 ${value} 是 ${kind}，与类型 ${spec.type} 不符`;
  }
  return null;
}
