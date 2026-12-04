import type { WorkflowBody } from './types';

/**
 * A local crash backup of unsaved edits. It is only a per-browser recovery
 * aid; the server draft is authoritative.
 */
export interface DraftBackup {
  revision: number;
  body: WorkflowBody;
  client_save_id: string;
  savedAt: string;
}

function key(workflow: string): string {
  return `foundry.workflow-draft.${workflow}`;
}

/**
 * Whether a stored value is a body this editor can render.
 *
 * The key is not ours alone: an older build of this page may have written a different schema,
 * the user or a script can edit it, and a write that hit the quota can leave half a value
 * behind (`JSON.parse` either fails or succeeds, it does not check the shape). The recovery
 * path hands the result to `applyBody` and then to autosave, and every consumer reads
 * `body.stages` while rendering, so an unchecked object shows up as a blank editor with an
 * exception pointing at the renderer rather than at the backup.
 */
function isWorkflowBody(value: unknown): value is WorkflowBody {
  if (typeof value !== 'object' || value === null) return false;
  const body = value as Partial<WorkflowBody>;
  if (typeof body.schema_version !== 'number') return false;
  if (typeof body.initial_stage !== 'string' && body.initial_stage !== null) return false;
  if (!Array.isArray(body.stages)) return false;
  if (!body.stages.every((stage) => typeof stage === 'object' && stage !== null && typeof stage.name === 'string')) {
    return false;
  }
  if (body.roles !== undefined && !Array.isArray(body.roles)) return false;
  if (body.vars !== undefined && (typeof body.vars !== 'object' || body.vars === null)) return false;
  return true;
}

export function readBackup(workflow: string): DraftBackup | null {
  try {
    const raw = localStorage.getItem(key(workflow));
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<DraftBackup>;
    if (
      typeof parsed.revision !== 'number' ||
      !isWorkflowBody(parsed.body) ||
      typeof parsed.client_save_id !== 'string' ||
      typeof parsed.savedAt !== 'string'
    ) {
      // Unusable: drop it so the editor stops offering a recovery that cannot be rendered.
      localStorage.removeItem(key(workflow));
      return null;
    }
    return parsed as DraftBackup;
  } catch {
    return null;
  }
}

export function writeBackup(
  workflow: string,
  revision: number,
  body: WorkflowBody,
  clientSaveId: string,
): void {
  try {
    const backup: DraftBackup = {
      revision,
      body,
      client_save_id: clientSaveId,
      savedAt: new Date().toISOString(),
    };
    localStorage.setItem(key(workflow), JSON.stringify(backup));
  } catch {
    // Private mode, quota, or disabled storage: editing must keep working.
  }
}

export function clearBackup(workflow: string): void {
  try {
    localStorage.removeItem(key(workflow));
  } catch {
    // Ignore.
  }
}
