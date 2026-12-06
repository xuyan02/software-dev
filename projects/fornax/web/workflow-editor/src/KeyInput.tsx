import { useEffect, useRef, useState } from 'react';

/**
 * A single-line field that is committed on blur/Enter and abandoned on Escape.
 *
 * `onCommit` answers with the reason a value was refused (`null` when it was applied), and that
 * message is shown under the field with `aria-invalid` on the input (`docs/design/
 * workflow-editor-interaction.md` §13.1). The refusal stays inside the field, not in the panel
 * that renders it: a panel component is reused when the selection moves to another object
 * (`RoleInspector` for one role, `StageInspector` for one stage), so a message held there was
 * shown under the *next* object's field, describing a value that was fine. `invalid` carries
 * the same message for a value that is already stored and would fail publish, so a draft
 * written through the API is marked in place too.
 */
export function KeyInput({
  value,
  onCommit,
  label,
  readOnly,
  field,
  invalid: storedProblem = null,
  fallback,
  placeholder,
  ariaLabel,
}: {
  value: string;
  /** Applies `next`; returns why it was refused, or `null` when it was applied. */
  onCommit(next: string): string | null;
  label: string;
  readOnly: boolean;
  field?: string;
  /** Why the stored `value` cannot be kept, or `null` (a draft written through the API). */
  invalid?: string | null;
  /** Committed instead of an empty draft; a display name falls back to the variable name. */
  fallback?: string;
  placeholder?: string;
  /** Used when `label` is empty, e.g. inside the compact variable row. */
  ariaLabel?: string;
}) {
  const [draft, setDraft] = useState(value);
  const [rejected, setRejected] = useState<string | null>(null);
  // Escape has to *cancel*, and it cannot do that by setting the draft back to `value`: the
  // `setState` above only schedules a render, while the `blur()` right after it dispatches
  // `focusout` synchronously - so `onBlur` still sees this render's closure, where `draft` is
  // the text the user just typed and `value` is the old name. `draft === value` then does not
  // hold and the commit runs: the rename is applied (a stage rename also rewrites
  // `initial_stage` / `transitions[].to` / `reject_to` / `retry_to` and pushes an undo entry)
  // although the user pressed Escape. The flag is what `onBlur` reads instead, so cancelling
  // does not depend on a render having happened in between.
  const cancelled = useRef(false);
  useEffect(() => {
    setDraft(value);
    setRejected(null);
  }, [value]);
  // `storedProblem` describes `value`, so it only applies while the field shows that value; a
  // draft the user is still editing is described by the refusal of its own commit. The
  // comparison is against the stored value *as it is*: trimming the draft here made the branch
  // unreachable for every value with leading or trailing whitespace - the very values (a blank
  // `display_name`, an assignment written through the API as `" x "`) that publish refuses - so
  // the field looked normal while `invalid` was dropped. `onBlur` commits the trimmed text and
  // `useEffect` then puts `value` back in the draft, so "unmodified" always means `draft ===
  // value` here (`draft.trim() === value` also made the two disagree for `" x "`).
  const problem = rejected ?? (draft === value ? storedProblem : null);
  return (
    <label className="field">
      {label}
      <input
        value={draft}
        readOnly={readOnly}
        data-field={field}
        placeholder={placeholder}
        aria-label={ariaLabel}
        aria-invalid={problem !== null || undefined}
        onChange={(event) => {
          cancelled.current = false;
          setDraft(event.target.value);
          setRejected(null);
        }}
        onBlur={() => {
          if (cancelled.current) {
            cancelled.current = false;
            return;
          }
          const trimmed = draft.trim();
          const next =
            trimmed === '' && fallback !== undefined ? fallback : trimmed;
          if (next === value) {
            setDraft(next);
            setRejected(null);
            return;
          }
          const message = onCommit(next);
          setRejected(message);
          if (message === null) setDraft(next);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') event.currentTarget.blur();
          if (event.key === 'Escape') {
            cancelled.current = true;
            setDraft(value);
            setRejected(null);
            event.currentTarget.blur();
          }
        }}
      />
      {problem !== null && <span className="error-text">{problem}</span>}
    </label>
  );
}
