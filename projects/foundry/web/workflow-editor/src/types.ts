/** Wire types shared with the control plane's workflow API. */

export type RoleKind = 'human' | 'agent';

/**
 * Task states. `set_state` in an entry effect accepts everything but `completed` (the server
 * refuses that one with `set_state_completed`): `failed` marks the entry as this round's
 * failure, which a maintainer can then `retry` or `abandon`.
 */
export type TaskState = 'pending' | 'in_progress' | 'failed' | 'completed';

/**
 * The states an entry effect may set: everything but `completed`. Keeping this as its own
 * type means a `set_state` effect that would be refused by the server (`set_state_completed`)
 * cannot be constructed by the editor, a template or a test fixture in the first place.
 */
export type SetState = Exclude<TaskState, 'completed'>;

export type VarType = 'bool' | 'string' | 'int' | 'actor_set';

export type EventKind =
  | 'task.created'
  | 'task.state_changed'
  | 'child.created'
  | 'child.state_changed';

export interface RoleSpec {
  name: string;
  kind: RoleKind;
  /** Agent workflow for agent roles; human identity for human roles. */
  assignment: string;
}

export type InitialValue = boolean | number | string;

export interface VarSpec {
  type: VarType;
  display_name: string;
  /** The value the variable starts with. `actor_set` variables start empty. */
  initial?: InitialValue;
  /**
   * Task variables only: reset to the declared initial value when `retry` starts a new
   * round. Failure exits read task-level progress budgets (`blocked_rounds`,
   * `resubmit_rounds`), so a retried round that keeps the spent budget ends in the same
   * failure on its first step.
   */
  reset_on_retry?: boolean;
}

export interface OperationSpec {
  name: string;
  display_name: string;
  description: string;
  roles: string[];
  action: string;
}

export interface EventSpec {
  event: EventKind;
  action: string;
}

export interface CreateChild {
  workflow: string;
  title: string;
}

export type CreatedEffect =
  | { set_state: SetState }
  | { create_child: CreateChild };

export interface TransitionSpec {
  on: string;
  /** Runs after `on` matched and before entering `to`. */
  action: string;
  /** A declared stage name, or `ended`. */
  to: string;
}

export interface WorkflowStage {
  name: string;
  active_roles: string[];
  vars: Record<string, VarSpec>;
  operations: OperationSpec[];
  events: EventSpec[];
  created: CreatedEffect[];
  transitions: TransitionSpec[];
  /** Failure recovery: where a platform retry enters. */
  reject_to?: string | null;
  retry_to?: string | null;
}

export interface WorkflowBody {
  schema_version: number;
  roles: RoleSpec[];
  /** Task variables. They survive stage changes. */
  vars: Record<string, VarSpec>;
  initial_stage: string | null;
  stages: WorkflowStage[];
}

export type WorkflowOwner =
  | { kind: 'platform' }
  | { kind: 'account'; account_id: string; display_name: string };

export interface WorkflowDefinition {
  id: string;
  title: string;
  owner: WorkflowOwner;
  latest_version: number | null;
  draft_revision: number | null;
  editable: boolean;
  created_at: string;
  updated_at: string;
}

export interface WorkflowVersionInfo {
  version: number;
  published_by_account_id: string | null;
  published_by_display_name: string;
  published_at: string;
}

export interface WorkflowVersion {
  workflow_id: string;
  version: number;
  body: WorkflowBody;
  published_by_account_id: string | null;
  published_by_display_name: string;
  published_at: string;
}

export interface WorkflowDraftView {
  workflow_id: string;
  revision: number;
  body: WorkflowBody;
  updated_by_account_id: string;
  updated_at: string;
}

export interface StagePosition {
  x: number;
  y: number;
}

export interface WorkflowLayout {
  positions: Record<string, StagePosition>;
}

export interface ValidationIssue {
  path: string;
  code: string;
  message: string;
}

export interface Validation {
  errors: ValidationIssue[];
  warnings: ValidationIssue[];
}

export interface DraftSaved {
  revision: number;
  updated_at: string;
}

export interface WorkflowPublished {
  version: number;
  revision: number;
  warnings: ValidationIssue[];
}

export function emptyBody(): WorkflowBody {
  return {
    schema_version: 1,
    roles: [],
    vars: {},
    initial_stage: null,
    stages: [],
  };
}

export function emptyStage(name: string): WorkflowStage {
  return {
    name,
    active_roles: [],
    vars: {},
    operations: [],
    events: [],
    created: [],
    transitions: [],
  };
}
