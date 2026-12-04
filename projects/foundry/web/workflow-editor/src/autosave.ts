import { ApiError, api } from './api';
import { clearBackup, writeBackup } from './backup';
import type { WorkflowBody } from './types';

export type SaveState =
  | 'saved'
  | 'dirty'
  | 'saving'
  | 'retrying'
  | 'failed'
  | 'conflict';

interface Snapshot {
  body: WorkflowBody;
  saveId: string;
}

export interface DraftSaverCallbacks {
  onState(state: SaveState): void;
  onSaved(revision: number, body: WorkflowBody): void;
  onConflict(currentRevision: number | null): void;
  /**
   * A save failed. `body` is the body the server actually validated (the
   * snapshot that was PUT), not whatever the editor holds now: a failure that
   * arrives while the user kept typing must not be shown against the new text.
   */
  onFailure?(error: unknown, body: string): void;
}

const DEBOUNCE_MS = 600;
/**
 * How often an edit may rewrite the localStorage crash backup. The backup is a recovery aid, so
 * it can trail the editor by a second; typing must not pay a full serialisation per keystroke.
 */
const BACKUP_INTERVAL_MS = 1000;
const MAX_WAIT_MS = 5000;
const MAX_RETRY_MS = 30000;

function clone(body: WorkflowBody): WorkflowBody {
  return structuredClone(body);
}

/**
 * Debounced, single-flight draft autosave.
 *
 * The saver owns the authoritative revision: every successful save advances it
 * from the server response, and every retry reuses the snapshot it was born
 * from. New edits always produce a new `client_save_id`.
 */
export class DraftSaver {
  private revision: number;
  private pending: Snapshot | null = null;
  private inFlight = false;
  private state: SaveState = 'saved';
  private debounceTimer: ReturnType<typeof setTimeout> | null = null;
  private maxWaitTimer: ReturnType<typeof setTimeout> | null = null;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private retryDelay = 1000;
  private waiters: Array<(ok: boolean) => void> = [];
  private epoch = 0;
  private disposed = false;
  private suspended = false;
  private lastBackupAt = 0;
  private backupDue = false;

  constructor(
    private readonly workflow: string,
    revision: number,
    private readonly getBody: () => WorkflowBody,
    private readonly callbacks: DraftSaverCallbacks,
  ) {
    this.revision = revision;
  }

  getRevision(): number {
    return this.revision;
  }

  hasUnsaved(): boolean {
    return (
      this.pending !== null ||
      this.state === 'dirty' ||
      this.state === 'saving' ||
      this.state === 'retrying' ||
      this.state === 'failed'
    );
  }

  /** Records a local edit and schedules the debounced save. */
  markDirty(body: WorkflowBody): void {
    if (this.disposed) return;
    if (this.state === 'conflict') {
      this.writeBackup(body, crypto.randomUUID(), true);
      return;
    }
    const saveId = crypto.randomUUID();
    this.pending = { body: clone(body), saveId };
    // The backup is a crash-recovery aid, not the save: writing it on every keystroke serialised
    // the whole draft and hit synchronous `localStorage` from the render thread, so it is
    // throttled here and forced whenever a save is about to leave (see `writePendingBackup`).
    this.writeBackup(body, saveId, false);
    this.setState('dirty');
    this.schedule(DEBOUNCE_MS);
    if (this.maxWaitTimer === null) {
      this.maxWaitTimer = setTimeout(() => this.save(), MAX_WAIT_MS);
    }
  }

  /**
   * Writes the crash backup, at most once per `BACKUP_INTERVAL_MS` unless `force`d.
   *
   * `localStorage.setItem` is synchronous and the value is the whole draft (every script, every
   * stage), so a write per keystroke made typing cost O(draft bytes) per character. The backup
   * only has to be newer than the last durable one by a beat; `writePendingBackup`, `saveKeepalive`
   * and `dispose` force a write so nothing is lost on the paths that matter.
   */
  private writeBackup(
    body: WorkflowBody,
    saveId: string,
    force: boolean,
  ): void {
    const now = Date.now();
    if (!force && now - this.lastBackupAt < BACKUP_INTERVAL_MS) {
      this.backupDue = true;
      return;
    }
    this.lastBackupAt = now;
    this.backupDue = false;
    writeBackup(this.workflow, this.revision, body, saveId);
  }

  /**
   * Whether a publish currently owns the revision. `flush()` answers `false`
   * while suspended, which is not a save failure - callers that treat it as one
   * show "保存未完成，请检查冲突或错误。" to a user whose only problem is a
   * publish in flight.
   */
  isSuspended(): boolean {
    return this.suspended;
  }

  /** Saves immediately and resolves once the pending edits are durable. */
  flush(): Promise<boolean> {
    if (this.state === 'conflict') return Promise.resolve(false);
    // Suspended means a publish owns the revision right now; there is nothing
    // this call could safely save, so do not leave the caller waiting.
    if (this.suspended) return Promise.resolve(false);
    if (!this.pending && !this.inFlight) return Promise.resolve(true);
    return new Promise((resolve) => {
      this.waiters.push(resolve);
      this.clearTimers();
      this.save();
    });
  }

  /**
   * Explicitly overwrites the server draft with the current body after a
   * conflict, using the revision the server reported.
   */
  overwrite(currentRevision: number): void {
    this.epoch += 1;
    this.revision = currentRevision;
    this.retryDelay = 1000;
    this.pending = { body: clone(this.getBody()), saveId: crypto.randomUUID() };
    this.writePendingBackup();
    this.setState('dirty');
    this.save();
  }

  /** Adopts a server draft after the user chose to discard local edits. */
  reset(revision: number): void {
    this.epoch += 1;
    this.revision = revision;
    this.pending = null;
    this.retryDelay = 1000;
    this.clearTimers();
    clearBackup(this.workflow);
    this.setState('saved');
    this.resolveWaiters(false);
  }

  /**
   * Stop autosave while a publish round-trip is in flight. Local edits keep
   * being recorded (and backed up) but are not sent against the revision the
   * publish is about to advance.
   */
  suspend(): void {
    this.suspended = true;
    this.clearTimers();
  }

  /** Resume autosave and send whatever was recorded while suspended. */
  resume(): void {
    this.suspended = false;
    if (this.pending !== null) {
      this.setState('dirty');
      this.schedule(0);
    }
  }

  /** Last-chance save on page hide; failures are irrelevant by then. */
  saveKeepalive(): void {
    if (this.disposed || this.state === 'conflict') return;
    // Suspended means a publish round-trip owns the revision: a PUT from here would carry the
    // revision the publish is about to advance, so the publish would come back 409 and the
    // page would report a conflict it caused itself. The pending body stays in the backup and
    // is sent by `resume()` (or by the reset path) once the publish finished.
    if (this.suspended) return;
    if (!this.hasUnsaved()) return;
    // A save is already on the wire. Sending a second PUT with the same
    // revision but a new client_save_id misses the server's dedupe and makes
    // the in-flight save fail with a 409 this page caused itself.
    if (this.inFlight || this.state === 'saving') return;
    const body = this.pending?.body ?? this.getBody();
    const saveId = this.pending?.saveId ?? crypto.randomUUID();
    this.writeBackup(body, saveId, true);
    void api
      .saveDraft(this.workflow, body, saveId, this.revision, true)
      .catch(() => {
        // The localStorage backup covers a failed keepalive.
      });
  }

  dispose(): void {
    // A throttled backup may still be owed: write it before the saver goes away, otherwise the
    // last edits before unmount would have no crash backup at all.
    if (this.backupDue && this.pending) this.writePendingBackup();
    this.disposed = true;
    this.clearTimers();
    this.resolveWaiters(false);
  }

  private schedule(ms: number): void {
    if (this.debounceTimer !== null) clearTimeout(this.debounceTimer);
    this.debounceTimer = setTimeout(() => this.save(), ms);
  }

  private save(): void {
    this.clearTimers();
    if (
      this.disposed ||
      this.suspended ||
      this.state === 'conflict' ||
      this.inFlight ||
      !this.pending
    ) {
      return;
    }
    const snapshot = this.pending;
    this.pending = null;
    this.inFlight = true;
    this.setState('saving');
    const epoch = this.epoch;
    api
      .saveDraft(
        this.workflow,
        snapshot.body,
        snapshot.saveId,
        this.revision,
      )
      .then((saved) => {
        if (epoch !== this.epoch || this.disposed) return;
        this.revision = saved.revision;
        this.retryDelay = 1000;
        this.callbacks.onSaved(saved.revision, snapshot.body);
        if (this.pending) {
          this.setState('dirty');
          this.schedule(0);
        } else {
          clearBackup(this.workflow);
          this.setState('saved');
          this.resolveWaiters(true);
        }
      })
      .catch((error: unknown) => {
        if (epoch !== this.epoch || this.disposed) return;
        this.fail(snapshot, error);
      })
      .finally(() => {
        this.inFlight = false;
        if (this.pending && this.state === 'dirty') this.schedule(0);
      });
  }

  private fail(snapshot: Snapshot, error: unknown): void {
    // The callback is typed `string` and the consumer compares it with the editor's current
    // body, which it stores as `JSON.stringify(body)` (`Editor.tsx`: `validationBody`). Handing
    // over the `WorkflowBody` object itself made `tsc --noEmit` fail and, worse, made
    // `validationBody !== JSON.stringify(body)` always true - so the server's verdict on a
    // failed save was never counted as fresh and its errors were never shown.
    this.callbacks.onFailure?.(error, JSON.stringify(snapshot.body));
    if (error instanceof ApiError && error.status === 409) {
      this.pending = snapshot;
      this.setState('conflict');
      const current = error.details.current_revision ?? null;
      this.callbacks.onConflict(current);
      this.resolveWaiters(false);
      return;
    }
    const retryable = !(error instanceof ApiError) || error.status >= 500;
    this.pending ??= snapshot;
    if (!retryable) {
      this.setState('failed');
      this.resolveWaiters(false);
      return;
    }
    this.setState('retrying');
    // The save is retried, but `flush()` must not wait forever: its callers
    // (leaving the page, publishing) would hang with no visible result. They
    // get `false` and can warn the user while the retry continues.
    this.resolveWaiters(false);
    this.retryTimer = setTimeout(() => this.save(), this.retryDelay);
    this.retryDelay = Math.min(this.retryDelay * 2, MAX_RETRY_MS);
  }

  /**
   * Forces the crash backup for the pending edits.
   *
   * Paths that must not rely on the throttle call this: a save is about to leave (the snapshot
   * is the body the server will validate, so the backup has to be at least as new), a conflict
   * overwrite, and disposal.
   */
  private writePendingBackup(): void {
    if (!this.pending) return;
    this.writeBackup(this.pending.body, this.pending.saveId, true);
  }

  private setState(state: SaveState): void {
    if (this.state === state) return;
    this.state = state;
    this.callbacks.onState(state);
  }

  private resolveWaiters(ok: boolean): void {
    const waiters = this.waiters;
    this.waiters = [];
    for (const resolve of waiters) resolve(ok);
  }

  private clearTimers(): void {
    if (this.debounceTimer !== null) clearTimeout(this.debounceTimer);
    if (this.maxWaitTimer !== null) clearTimeout(this.maxWaitTimer);
    if (this.retryTimer !== null) clearTimeout(this.retryTimer);
    this.debounceTimer = null;
    this.maxWaitTimer = null;
    this.retryTimer = null;
  }
}
