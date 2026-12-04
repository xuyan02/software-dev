import { useEffect, useRef, useState } from 'react';
import { isKey, RESULT_VARIABLE, type EditOptions } from './model';
import type { InitialValue, VarSpec, VarType } from './types';

export const VAR_TYPES: VarType[] = ['bool', 'string', 'int', 'actor_set'];

export const VAR_TYPE_LABELS: Record<VarType, string> = {
  bool: 'bool（布尔）',
  string: 'string（字符串）',
  int: 'int（整数）',
  actor_set: 'actor_set（actor 集合）',
};

function displayValue(spec: VarSpec): string {
  if (spec.initial === undefined) return '默认';
  return String(spec.initial);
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
 * A draft written through the API or the CLI (or copied from an older definition) can carry an
 * `initial` of the wrong type, or any `initial` at all on an `actor_set` variable. Publish
 * refuses both with `initial_variable_type` on `stages[i].vars.<name>.initial`, and the editor
 * is where its author reads that error - so the value has to be visible and removable here.
 * Rendering nothing for it (the `actor_set` case returned `null`, so the panel showed no
 * initial control at all) or rendering it through a control of the *declared* type hid exactly
 * the mismatch the check complains about: `"5"` looked like a valid int, a `string` looked like
 * an unchecked bool.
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

export function KeyInput({
  value,
  onCommit,
  label,
  readOnly,
  field,
  invalid: storedInvalid = false,
}: {
  value: string;
  onCommit(value: string): boolean;
  label: string;
  readOnly: boolean;
  field?: string;
  /** Whether the committed `value` already fails the caller's check, e.g. an old draft. */
  invalid?: boolean;
}) {
  const [draft, setDraft] = useState(value);
  const [rejected, setRejected] = useState(false);
  // Escape has to *cancel*, and it cannot do that by setting the draft back to `value`: the
  // `setState` above only schedules a render, while the `blur()` right after it dispatches
  // `focusout` synchronously - so `onBlur` still sees this render's closure, where `draft` is
  // the text the user just typed and `value` is the old name. `draft.trim() === value` then
  // does not hold and the commit runs: the rename is applied (a stage rename also rewrites
  // `initial_stage` / `transitions[].to` / `reject_to` / `retry_to` and pushes an undo entry)
  // although the user pressed Escape. The flag is what `onBlur` reads instead, so cancelling
  // does not depend on a render having happened in between.
  const cancelled = useRef(false);
  useEffect(() => {
    setDraft(value);
    setRejected(false);
  }, [value]);
  return (
    <label className="field">
      {label}
      <input
        value={draft}
        readOnly={readOnly}
        data-field={field}
        aria-invalid={storedInvalid || rejected || undefined}
        onChange={(event) => {
          cancelled.current = false;
          setDraft(event.target.value);
          setRejected(false);
        }}
        onBlur={() => {
          if (cancelled.current) {
            cancelled.current = false;
            return;
          }
          if (draft.trim() === value) return;
          const ok = onCommit(draft.trim());
          setRejected(!ok);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') event.currentTarget.blur();
          if (event.key === 'Escape') {
            cancelled.current = true;
            setDraft(value);
            setRejected(false);
            event.currentTarget.blur();
          }
        }}
      />
    </label>
  );
}

function InitialField({
  spec,
  readOnly,
  onChange,
}: {
  spec: VarSpec;
  readOnly: boolean;
  onChange(initial: InitialValue | undefined): void;
}) {
  if (readOnly) return null;
  if (spec.type === 'actor_set') return null;
  if (spec.type === 'bool') {
    return (
      <label className="checkbox">
        <input
          type="checkbox"
          checked={spec.initial === true}
          disabled={readOnly}
          onChange={(event) =>
            onChange(event.target.checked ? true : undefined)
          }
        />
        初始 true
      </label>
    );
  }
  return (
    <input
      className="var-initial"
      type={spec.type === 'int' ? 'number' : 'text'}
      value={spec.initial === undefined ? '' : String(spec.initial)}
      readOnly={readOnly}
      placeholder="初始值"
      aria-label={`${spec.display_name} 初始值`}
      onChange={(event) => {
        const value = event.target.value;
        if (value === '') {
          onChange(undefined);
        } else if (spec.type === 'int') {
          const parsed = Number(value);
          onChange(Number.isInteger(parsed) ? parsed : undefined);
        } else {
          onChange(value);
        }
      }}
    />
  );
}

export function VariablesEditor({
  vars,
  readOnly,
  taskScope = false,
  existing = [],
  emptyHint,
  highlight,
  references,
  onChange,
}: {
  vars: Record<string, VarSpec>;
  readOnly: boolean;
  /** Task variables: offer the `reset_on_retry` flag. */
  taskScope?: boolean;
  /** Names that are already taken elsewhere and cannot be used here. */
  existing?: string[];
  emptyHint: string;
  highlight?: string | null;
  /** Places a variable is referenced; used for the delete confirmation. */
  references?: (name: string) => string[];
  onChange(next: Record<string, VarSpec>, options?: EditOptions): void;
}) {
  const [name, setName] = useState('');
  const [type, setType] = useState<VarType>('bool');
  const [displayName, setDisplayName] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const entries = Object.entries(vars);

  const validName = (candidate: string, from?: string): string | null => {
    if (!isKey(candidate)) {
      return '变量名必须以小写字母开头，只能包含小写字母、数字和下划线。';
    }
    if (candidate === RESULT_VARIABLE) {
      return 'result 是内置任务级 string 变量，不能声明为变量。';
    }
    if (candidate !== from && (candidate in vars || existing.includes(candidate))) {
      return `变量 ${candidate} 已存在。`;
    }
    return null;
  };

  const rename = (from: string, to: string): boolean => {
    if (from === to) return true;
    const problem = validName(to, from);
    if (problem) {
      setError(problem);
      return false;
    }
    setError(null);
    const remaining = references?.(from).length ?? 0;
    setNotice(
      remaining > 0
        ? `${remaining} 处脚本仍使用旧名称 ${from}，校验会定位；请按需手动修改。`
        : null,
    );
    onChange(
      Object.fromEntries(
        Object.entries(vars).map(([key, spec]) =>
          key === from ? [to, spec] : [key, spec],
        ),
      ),
      { coalesce: true, label: `重命名变量 ${from}` },
    );
    return true;
  };

  const add = () => {
    const variableName = name.trim();
    const problem = validName(variableName);
    if (problem) {
      setError(problem);
      return;
    }
    setError(null);
    setNotice(null);
    setName('');
    setDisplayName('');
    onChange({
      ...vars,
      [variableName]: { type, display_name: displayName || variableName },
    });
  };

  const remove = (key: string) => {
    const used = references?.(key) ?? [];
    const message =
      used.length > 0
        ? `删除变量 ${key}？以下位置仍在使用它，删除后会校验失败：\n${used.join('\n')}`
        : `删除变量 ${key}？`;
    if (!window.confirm(message)) return;
    const next = { ...vars };
    delete next[key];
    onChange(next);
  };

  if (readOnly) {
    if (entries.length === 0) {
      return <span className="hint">{emptyHint}</span>;
    }
    return (
      <dl className="doc-list">
        {entries.map(([key, spec]) => (
          <div
            className={[
              'doc-var',
              key === highlight ? 'field-flash' : '',
            ]
              .filter(Boolean)
              .join(' ')}
            key={key}
            data-var={key}
          >
            <dt>
              {spec.display_name}
              <span className="doc-key">{key}</span>
            </dt>
            <dd>
              {VAR_TYPE_LABELS[spec.type]}
              {spec.initial !== undefined &&
                ` · 初始 ${displayValue(spec)}${
                  initialMismatch(spec) ? '（与类型不符，发布会被拒绝）' : ''
                }`}
              {spec.reset_on_retry === true &&
                (taskScope
                  ? ' · 重试时重置'
                  : ' · 重试时重置（stage 变量不支持，发布会被拒绝）')}
            </dd>
          </div>
        ))}
      </dl>
    );
  }

  return (
    <div className="stack">
      {entries.length === 0 && <span className="hint">{emptyHint}</span>}
      {entries.map(([key, spec]) => (
        <div
          className={[
            'field',
            'var-field',
            key === highlight ? 'field-flash' : '',
          ]
            .filter(Boolean)
            .join(' ')}
          key={key}
          data-var={key}
        >
          <div className="var-row">
            <KeyInput
              key={key}
              value={key}
              label=""
              readOnly={false}
              field={`var-name:${key}`}
              onCommit={(next) => rename(key, next)}
            />
            <select
              value={spec.type}
              aria-label={`${key} 类型`}
              onChange={(event) =>
                onChange(
                  {
                    ...vars,
                    [key]: {
                      ...spec,
                      type: event.target.value as VarType,
                      initial: undefined,
                    },
                  },
                  { label: `修改变量 ${key} 类型` },
                )
              }
            >
              {VAR_TYPES.map((item) => (
                <option key={item} value={item}>
                  {item}
                </option>
              ))}
            </select>
            <input
              value={spec.display_name}
              placeholder="显示名"
              aria-label={`${key} display_name`}
              onChange={(event) =>
                onChange(
                  {
                    ...vars,
                    [key]: { ...spec, display_name: event.target.value },
                  },
                  { coalesce: true, label: `修改变量 ${key} 显示名` },
                )
              }
            />
            {/* An `initial` the controls cannot represent is a draft the API/CLI can write:
                `actor_set` with any `initial`, or a value of another JSON type. Publish refuses
                both (`initial_variable_type`), so the row has to show the value it carries and
                offer a way out; the ordinary control would display it as if it were a valid
                value of the declared type, and `actor_set` had no control at all. */}
            {initialMismatch(spec) ? (
              <label
                className="checkbox"
                title={`${initialMismatch(spec)}；发布校验会以 initial_variable_type 拒绝它，取消勾选即可清除。`}
              >
                <input
                  type="checkbox"
                  checked
                  aria-label={`${key} 清除与类型不符的初始值`}
                  onChange={() =>
                    onChange(
                      { ...vars, [key]: { ...spec, initial: undefined } },
                      { label: `清除变量 ${key} 的初始值` },
                    )
                  }
                />
                清除初始值 {displayValue(spec)}（与类型不符）
              </label>
            ) : (
              <InitialField
                spec={spec}
                readOnly={false}
                onChange={(initial) =>
                  onChange(
                    { ...vars, [key]: { ...spec, initial } },
                    { label: `修改变量 ${key} 初始值` },
                  )
                }
              />
            )}
            {taskScope ? (
              <label
                className="checkbox"
                title="retry 开始新一轮时把这个任务变量置回初始值；失败出口读的进度计数需要它，否则重试会带着上一轮花掉的预算进入新一轮"
              >
                <input
                  type="checkbox"
                  checked={spec.reset_on_retry === true}
                  aria-label={`${key} 重试时重置`}
                  onChange={(event) =>
                    onChange(
                      {
                        ...vars,
                        [key]: {
                          ...spec,
                          reset_on_retry: event.target.checked ? true : undefined,
                        },
                      },
                      { label: `修改变量 ${key} 重试时重置` },
                    )
                  }
                />
                重试时重置
              </label>
            ) : (
              // `reset_on_retry` on a stage variable is a publish error
              // (`reset_on_retry_on_stage_variable`): a stage variable is rebuilt on every
              // entry already. A draft written through the API or the CLI can still carry the
              // flag, and the editor is where its author reads the error, so the flag has to
              // be removable here - otherwise the only way to clear it is deleting the whole
              // variable (and every script that mentions it) or editing the JSON by hand.
              spec.reset_on_retry === true && (
                <label
                  className="checkbox"
                  title="stage 变量每次进入都会按声明重新初始化，reset_on_retry 只对 task 变量有效；发布校验会以 reset_on_retry_on_stage_variable 拒绝它。取消勾选即可清除这条标志。"
                >
                  <input
                    type="checkbox"
                    checked
                    aria-label={`${key} 重试时重置（stage 变量不支持，取消勾选清除）`}
                    onChange={() =>
                      onChange(
                        {
                          ...vars,
                          [key]: { ...spec, reset_on_retry: undefined },
                        },
                        { label: `清除变量 ${key} 的重试时重置` },
                      )
                    }
                  />
                  重试时重置（stage 变量不支持，取消勾选清除）
                </label>
              )
            )}
            <button
              type="button"
              className="icon"
              title="删除变量"
              aria-label={`删除变量 ${key}`}
              onClick={() => remove(key)}
            >
              ×
            </button>
          </div>
        </div>
      ))}
      <div className="role-add">
        <input
          value={name}
          placeholder="变量名"
          aria-label="新变量名"
          onChange={(event) => setName(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') add();
          }}
        />
        <select
          value={type}
          aria-label="新变量类型"
          onChange={(event) => setType(event.target.value as VarType)}
        >
          {VAR_TYPES.map((item) => (
            <option key={item} value={item}>
              {item}
            </option>
          ))}
        </select>
        <input
          value={displayName}
          placeholder="显示名"
          aria-label="新变量显示名"
          onChange={(event) => setDisplayName(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') add();
          }}
        />
        <button type="button" className="secondary" onClick={add}>
          添加
        </button>
      </div>
      {error && <p className="error-text">{error}</p>}
      {notice && (
        <p className="hint" role="status">
          {notice}
        </p>
      )}
    </div>
  );
}
