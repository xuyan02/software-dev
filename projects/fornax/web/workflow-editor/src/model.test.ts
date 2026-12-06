import { describe, expect, it } from 'vitest';
import { autoLayout } from './layout';
import {
  END_NODE,
  MAX_DESCRIPTION_LEN,
  MAX_DISPLAY_NAME_LEN,
  MAX_GENERATED_TITLE_LEN,
  MAX_TITLE_COUNT_OFFSET,
  MAX_TITLE_TEMPLATE_LEN,
  RESERVED_OPERATION_NAMES,
  START_NODE,
  SCRIPT_RESERVED_WORDS,
  activeRoleNames,
  activeRoleProblems,
  addOperation,
  applyApprovalTemplate,
  declaredStages,
  deriveEdges,
  descriptionProblem,
  displayNameProblem,
  moveItem,
  operationNameInStageProblem,
  operationNameProblem,
  parseTitle,
  refusedTitleSegment,
  removeStage,
  removeStageCopies,
  renameStage,
  roleReferenceTargets,
  serializeTitle,
  stageContents,
  stageCopySummary,
  stageIncomingReferences,
  stageNameProblem,
  titleCountIdProblem,
  titleCountOffsetProblem,
  titleTemplateProblem,
  titleTextWithinBudget,
  uniqueOperationName,
  updateStage,
  variableNameProblem,
  variableReferences,
} from './model';
import type { WorkflowBody } from './types';

function body(): WorkflowBody {
  return {
    schema_version: 1,
    roles: [{ name: 'owner', kind: 'human', assignment: 'acceptor' }],
    vars: { attempts: { type: 'int', display_name: '尝试次数', initial: 0 } },
    initial_stage: 'start',
    stages: [
      {
        name: 'start',
        active_roles: ['owner'],
        vars: { done: { type: 'bool', display_name: '完成' } },
        operations: [
          {
            name: 'finish',
            display_name: '完成',
            description: '',
            roles: ['owner'],
            action: 'done = true',
          },
        ],
        events: [{ event: 'child.state_changed', action: 'done = true' }],
        created: [
          {
            create_child: {
              workflow: 'iteration',
              title: "Iteration {count_children('iteration') + 1}",
            },
          },
        ],
        transitions: [
          { on: 'done', action: '', to: 'review' },
          { on: 'false', action: '', to: 'nowhere' },
          { on: 'approved', action: "result = 'approved'", to: 'ended' },
        ],
      },
      {
        name: 'review',
        active_roles: [],
        vars: {},
        operations: [],
        events: [],
        created: [],
        transitions: [],
      },
    ],
  };
}

describe('title templates', () => {
  it('round-trips text, fields and counters', () => {
    const raw = "Iteration {count_children('iteration') + 1} · {task.title}";
    const segments = parseTitle(raw);
    expect(segments).not.toBeNull();
    expect(serializeTitle(segments!)).toBe(raw);
  });

  it('escapes literal braces', () => {
    const encoded = serializeTitle([{ kind: 'text', text: 'a{b}c' }]);
    expect(encoded).toBe('a{{b}}c');
    expect(parseTitle(encoded)).toEqual([{ kind: 'text', text: 'a{b}c' }]);
  });

  it('rejects expressions outside the title grammar', () => {
    expect(parseTitle('{task.state}')).toBeNull();
    expect(parseTitle('{trigger.child.workflow}')).toBeNull();
    expect(parseTitle('{}')).toBeNull();
    expect(parseTitle('{count_children(iteration)}')).toBeNull();
    expect(parseTitle('unclosed {')).toBeNull();
  });

  it('reports what publish or the parser refuses', () => {
    // `build` refuses an empty or over-long rendered title; both are publish errors for the
    // part the template decides on its own.
    expect(titleTemplateProblem('')).toContain('empty_title');
    expect(titleTemplateProblem('   ')).toContain('empty_title');
    expect(titleTemplateProblem('{task.title}')).toBeNull();
    expect(titleTemplateProblem("{count_children('x') + 1}")).toBeNull();
    expect(titleTemplateProblem('x'.repeat(MAX_GENERATED_TITLE_LEN))).toBeNull();
    expect(titleTemplateProblem('x'.repeat(MAX_GENERATED_TITLE_LEN + 1))).toContain(
      'title_too_long',
    );
    // The parser, not publish, bounds the source and the offset: such a body is refused while
    // the request is deserialized, so the field has to say so itself.
    expect(titleTemplateProblem('x'.repeat(MAX_TITLE_TEMPLATE_LEN + 1))).toContain(
      `${MAX_TITLE_TEMPLATE_LEN} 个字符`,
    );
    expect(
      titleTemplateProblem("{count_children('x') + 1001}"),
    ).toContain(`${MAX_TITLE_COUNT_OFFSET}`);
    expect(titleTemplateProblem('unclosed {')).toBeNull();
  });

  it('keeps a count id to the ids the parser accepts', () => {
    const segments = parseTitle("ab{count_children('x') + 1}")!;
    // A key is what `parse_count` requires; anything else would make the template unparseable
    // once the id is written into `{count_children('...')}`.
    expect(titleCountIdProblem(segments, 1, 'iteration')).toBeNull();
    expect(titleCountIdProblem(segments, 1, 'iteration_2')).toBeNull();
    expect(titleCountIdProblem(segments, 1, '')).toContain('必须填写');
    expect(titleCountIdProblem(segments, 1, 'Iteration')).not.toBeNull();
    expect(titleCountIdProblem(segments, 1, 'it-2')).not.toBeNull();
    expect(titleCountIdProblem(segments, 1, "it'")).not.toBeNull();
    // The id is part of the source, so it pays into the same budget the text segment does. One
    // character is already there (`x`), so the longest id that still fits replaces it.
    const longest =
      MAX_TITLE_TEMPLATE_LEN - serializeTitle(segments).length + 1;
    expect(titleCountIdProblem(segments, 1, 'a'.repeat(longest))).toBeNull();
    expect(titleCountIdProblem(segments, 1, 'a'.repeat(longest + 1))).toContain(
      `${MAX_TITLE_TEMPLATE_LEN}`,
    );
  });

  it('keeps a count offset to the offsets the parser accepts', () => {
    const segments = parseTitle("ab{count_children('x') + 1}")!;
    // `parse_count` reads the offset with `i64::from_str` inside `0..=MAX_TITLE_COUNT_OFFSET`,
    // and a number input also accepts `1.5`, `-1` and a cleared field: any of those makes the
    // whole template unparseable, i.e. a 422 at the request boundary with no field named.
    expect(titleCountOffsetProblem(segments, 1, '0')).toBeNull();
    expect(titleCountOffsetProblem(segments, 1, '7')).toBeNull();
    expect(titleCountOffsetProblem(segments, 1, '1e3')).toBeNull();
    expect(titleCountOffsetProblem(segments, 1, String(MAX_TITLE_COUNT_OFFSET))).toBeNull();
    expect(titleCountOffsetProblem(segments, 1, '1.5')).not.toBeNull();
    expect(titleCountOffsetProblem(segments, 1, '')).not.toBeNull();
    expect(titleCountOffsetProblem(segments, 1, '-1')).not.toBeNull();
    expect(titleCountOffsetProblem(segments, 1, String(MAX_TITLE_COUNT_OFFSET + 1))).toContain(
      `${MAX_TITLE_COUNT_OFFSET}`,
    );
    // The offset is part of the source too: growing `1` to `10` at the limit costs a character.
    const tail = "{count_children('x') + 1}";
    const full = parseTitle('a'.repeat(MAX_TITLE_TEMPLATE_LEN - tail.length) + tail)!;
    expect(titleCountOffsetProblem(full, 1, '1')).toBeNull();
    expect(titleCountOffsetProblem(full, 1, '10')).toContain(`${MAX_TITLE_TEMPLATE_LEN}`);
  });

  it('keeps a refused value on the template it was refused in', () => {
    // A value `parse_count` refuses is not written into the draft, so the field keeps it outside
    // the template - but the reason belongs to that one template. Two entry effects can carry the
    // same id or offset at the same segment index without either having been edited, so the value
    // cannot be the identity: the template source and the index are.
    const template = "ab{count_children('x') + 1}";
    const refused = {
      template,
      field: 'offset' as const,
      index: 1,
      reason: '计数偏移必须是整数：1.5',
    };
    expect(refusedTitleSegment(refused, template, 1, 'offset')).toBe(refused.reason);
    // Another template with the same segment value is another segment.
    expect(
      refusedTitleSegment(refused, "ab{count_children('x') + 1}cd", 1, 'offset'),
    ).toBeNull();
    expect(
      refusedTitleSegment(refused, "cd{count_children('x') + 1}", 1, 'offset'),
    ).toBeNull();
    // The segment's other input is not the one that refused.
    expect(refusedTitleSegment(refused, template, 1, 'id')).toBeNull();
    // Nor is another segment of the same template.
    expect(refusedTitleSegment(refused, template, 0, 'offset')).toBeNull();
    expect(refusedTitleSegment(null, template, 1, 'offset')).toBeNull();
  });

  it('keeps the text segment inside the source limit', () => {
    const segments = parseTitle("ab{count_children('x') + 1}")!;
    const room = MAX_TITLE_TEMPLATE_LEN - serializeTitle(segments.slice(1)).length;
    expect(titleTextWithinBudget(segments, 0, 'a'.repeat(room))).toHaveLength(room);
    // The other segments keep their characters; only the one being typed gives way.
    expect(titleTextWithinBudget(segments, 0, 'a'.repeat(room + 5))).toHaveLength(room);
    // A literal brace is two characters of source (`{{`), so it costs two of the budget.
    expect(titleTextWithinBudget(segments, 0, 'a'.repeat(room - 1) + '{')).toHaveLength(
      room - 1,
    );
    const text = parseTitle('ab')!;
    expect(titleTextWithinBudget(text, 0, 'a'.repeat(MAX_TITLE_TEMPLATE_LEN))).toHaveLength(
      MAX_TITLE_TEMPLATE_LEN,
    );
  });
});

describe('AST edits', () => {
  it('renaming a stage rewrites initial_stage and transition targets', () => {
    const renamed = renameStage(body(), 'review', 'qa');
    expect(renamed.initial_stage).toBe('start');
    expect(renamed.stages.map((stage) => stage.name)).toEqual(['start', 'qa']);
    expect(renamed.stages[0].transitions[0]).toEqual({
      on: 'done',
      action: '',
      to: 'qa',
    });
  });

  it('reports the references that block deleting a stage', () => {
    expect(stageIncomingReferences(body(), 'review')).toEqual([
      {
        kind: 'field',
        label: 'start 的转移 1',
        selection: { kind: 'transition', stage: 'start', index: 0 },
      },
    ]);
    // The initial stage is not a reference: deleting it clears `initial_stage`.
    expect(stageIncomingReferences(body(), 'start')).toEqual([]);
  });

  it('lists reject_to and retry_to targets held by another stage', () => {
    const draft = updateStage(body(), 'start', (stage) => {
      stage.reject_to = 'review';
      stage.retry_to = 'review';
    });
    expect(stageIncomingReferences(draft, 'review')).toEqual([
      {
        kind: 'field',
        label: 'start 的 reject_to（reject 时进入的 stage）',
        selection: { kind: 'stage', stage: 'start' },
      },
      {
        kind: 'field',
        label: 'start 的 retry_to（retry 时进入的 stage）',
        selection: { kind: 'stage', stage: 'start' },
      },
      {
        kind: 'field',
        label: 'start 的转移 1',
        selection: { kind: 'transition', stage: 'start', index: 0 },
      },
    ]);
  });

  it('does not block a delete on the references the stage holds itself', () => {
    // `start` is not the target of any other stage, so its own fields are the only candidates:
    // they live in the stage being deleted and go away with it, so nothing is left dangling.
    const heldByItself = updateStage(body(), 'start', (stage) => {
      stage.reject_to = 'start';
      stage.retry_to = 'start';
      stage.transitions.push({ on: 'true', action: '', to: 'start' });
    });
    expect(stageIncomingReferences(heldByItself, 'start')).toEqual([]);

    // A stage another stage does point at keeps that reference and gains nothing from its own
    // fields - `start`'s transition 1 still targets `review` and would dangle.
    const alsoReferenced = updateStage(body(), 'review', (stage) => {
      stage.reject_to = 'review';
      stage.retry_to = 'review';
      stage.transitions.push({ on: 'true', action: '', to: 'review' });
    });
    expect(stageIncomingReferences(alsoReferenced, 'review')).toEqual([
      {
        kind: 'field',
        label: 'start 的转移 1',
        selection: { kind: 'transition', stage: 'start', index: 0 },
      },
    ]);
  });

  it('reports the stages, operations and scripts that use a role', () => {
    const draft = updateStage(body(), 'review', (stage) => {
      stage.operations.push({
        name: 'check',
        display_name: '检查',
        description: '',
        roles: [],
        action: "reviewer = active_actors('owner')",
      });
      stage.events.push({
        event: 'child.state_changed',
        action: "notify(active_actors('owner'))",
      });
      stage.transitions.push({
        on: "size(active_actors('owner')) > 0",
        action: '',
        to: 'ended',
      });
    });
    expect(roleReferenceTargets(draft, 'owner')).toEqual([
      {
        kind: 'field',
        label: 'start 的 active_roles',
        selection: { kind: 'stage', stage: 'start' },
      },
      {
        kind: 'field',
        label: 'start 的操作 finish',
        selection: { kind: 'operation', stage: 'start', index: 0 },
      },
      {
        kind: 'field',
        label: 'review 的操作 check 的 action',
        selection: { kind: 'operation', stage: 'review', index: 0 },
      },
      {
        kind: 'field',
        label: 'review 的事件 child.state_changed 的 action',
        selection: { kind: 'event', stage: 'review', index: 0 },
      },
      {
        kind: 'field',
        label: 'review 的转移 1',
        selection: { kind: 'transition', stage: 'review', index: 0 },
      },
    ]);
  });

  it('reads a script role reference whatever the layout around it', () => {
    const withQa = body();
    withQa.roles.push({ name: 'qa', kind: 'agent', assignment: 'workflow' });
    const spaced = updateStage(withQa, 'review', (stage) => {
      stage.operations.push({
        name: 'spaced',
        display_name: '带空格的调用',
        description: '',
        roles: [],
        action: "reviewer = active_actors ( 'qa' )",
      });
      stage.events.push({
        event: 'child.state_changed',
        action: "approved = active_actors(\n  'qa')",
      });
      stage.transitions.push({
        on: "size(active_actors('qa' // 角色\n ) ) > 0",
        action: '',
        to: 'ended',
      });
    });
    expect(roleReferenceTargets(spaced, 'qa')).toEqual([
      {
        kind: 'field',
        label: 'review 的操作 spaced 的 action',
        selection: { kind: 'operation', stage: 'review', index: 0 },
      },
      {
        kind: 'field',
        label: 'review 的事件 child.state_changed 的 action',
        selection: { kind: 'event', stage: 'review', index: 0 },
      },
      {
        kind: 'field',
        label: 'review 的转移 1',
        selection: { kind: 'transition', stage: 'review', index: 0 },
      },
    ]);
  });

  it('ignores a role name in a comment or inside a string literal', () => {
    const withQa = body();
    withQa.roles.push({ name: 'qa', kind: 'agent', assignment: 'workflow' });
    const untouched = updateStage(withQa, 'review', (stage) => {
      stage.operations.push({
        name: 'commented',
        display_name: '注释掉的调用',
        description: '',
        roles: [],
        action: "// active_actors('qa') 已停用\ntrue",
      });
      stage.transitions.push({
        on: "task.title == 'active_actors(\\'qa\\')'",
        action: '',
        to: 'ended',
      });
    });
    expect(roleReferenceTargets(untouched, 'qa')).toEqual([]);
  });

  it('reports the fields that read or assign a variable', () => {
    expect(variableReferences(body(), 'done')).toEqual([
      'start 的操作 finish 的 action',
      'start 的事件 child.state_changed（第 1 个）的 action',
      'start 的转移 1 的 on',
    ]);
    expect(variableReferences(body(), 'attempts')).toEqual([]);
  });

  it('ignores a variable name in a comment, a literal or a path segment', () => {
    const withState = body();
    withState.vars.state = { type: 'string', display_name: '状态' };
    const lookalikes = updateStage(withState, 'review', (stage) => {
      stage.operations.push({
        name: 'note',
        display_name: '说明',
        description: '',
        roles: [],
        action: "// state 已停用\nnull",
      });
      stage.transitions.push({
        // `task.state` is a path, and the literal is not code.
        on: "task.state == 'state'",
        action: '',
        to: 'ended',
      });
    });
    expect(variableReferences(lookalikes, 'state')).toEqual([]);

    const realRead = updateStage(lookalikes, 'review', (stage) => {
      stage.transitions[0].on = "task.state == 'state' and state != 'x'";
    });
    expect(variableReferences(realRead, 'state')).toEqual([
      'review 的转移 1 的 on',
    ]);
  });

  it('does not count create_issue argument names as variable references', () => {
    const withTitle = body();
    withTitle.vars.title = { type: 'string', display_name: '标题' };
    const createOnly = updateStage(withTitle, 'review', (stage) => {
      stage.operations.push({
        name: 'file',
        display_name: '提 issue',
        description: '',
        roles: [],
        action: "create_issue(kind = 'bug', title = '标题')",
      });
    });
    // `title` there is the argument name the compiler reads as a key (`create_issue_statement`
    // requires an `Ident`), and `reads` / `writes` do not contain it either.
    expect(variableReferences(createOnly, 'title')).toEqual([]);

    // The scan resumes after the argument list, so a real use right after it still counts.
    const realWrite = updateStage(createOnly, 'review', (stage) => {
      stage.operations[0].action =
        "create_issue(kind = 'bug', title = '标题')\ntitle = '实际使用'";
    });
    expect(variableReferences(realWrite, 'title')).toEqual([
      'review 的操作 file 的 action',
    ]);

    // `==` is not a named argument: the plain scan still sees the variable after it.
    const compared = updateStage(createOnly, 'review', (stage) => {
      stage.transitions.push({ on: "'a' == title", action: '', to: 'ended' });
    });
    expect(variableReferences(compared, 'title')).toEqual([
      'review 的转移 1 的 on',
    ]);

    // The compiler eats `)` before reading the next key, so a trailing comma is a valid list:
    // `create_issue(kind = 'bug', title = '标题',)` has to skip the same way.
    const trailingComma = updateStage(createOnly, 'review', (stage) => {
      stage.operations[0].action = "create_issue(kind = 'bug', title = '标题',)";
    });
    expect(variableReferences(trailingComma, 'title')).toEqual([]);
    expect(variableReferences(trailingComma, 'kind')).toEqual([]);

    // Same list with a real write behind it: the cursor resumes after `)`.
    const trailingCommaThenWrite = updateStage(createOnly, 'review', (stage) => {
      stage.operations[0].action =
        "create_issue(kind = 'bug', title = '标题',)\ntitle = '实际使用'";
    });
    expect(variableReferences(trailingCommaThenWrite, 'title')).toEqual([
      'review 的操作 file 的 action',
    ]);
  });

  it('reports a stage variable only for the declaration that owns it', () => {
    const draft = body();
    // `review` declares a stage variable and its own transition reads it.
    draft.stages[1].vars.approved = { type: 'bool', display_name: '已批准' };
    draft.stages[1].transitions.push({
      on: 'approved',
      action: '',
      to: 'ended',
    });
    // A second declaration of the same name (`duplicate_stage_name`) reads its own variable.
    draft.stages.push({
      name: 'review',
      active_roles: [],
      vars: { approved: { type: 'bool', display_name: '已批准' } },
      operations: [],
      events: [],
      created: [],
      transitions: [{ on: 'approved', action: '', to: 'ended' }],
    });
    // Deleting the addressed declaration's variable does not break the copy - its script reads
    // the copy's own variable - and the copy's rows are not shown anywhere, so only the addressed
    // declaration's field is reported (not the same label twice).
    expect(variableReferences(draft, 'approved', 'review')).toEqual([
      'review 的转移 1 的 on',
    ]);
  });

  it('names the copy a task variable is read in', () => {
    const draft = body();
    // A task variable is visible to every declaration, so a copy's script is a reference - and the
    // copy's row has to be told apart from the addressed declaration's identical one.
    draft.stages[1].transitions.push({
      on: 'attempts > 0',
      action: '',
      to: 'ended',
    });
    draft.stages.push({
      name: 'review',
      active_roles: [],
      vars: {},
      operations: [],
      events: [],
      created: [],
      transitions: [{ on: 'attempts > 0', action: '', to: 'ended' }],
    });
    expect(variableReferences(draft, 'attempts')).toEqual([
      'review 的转移 1 的 on',
      'review 的第 2 份同名声明的转移 1 的 on',
    ]);
  });

  it('keeps row order when moving transitions', () => {
    const updated = updateStage(body(), 'start', (stage) => {
      stage.transitions.push({ on: 'true', action: '', to: 'review' });
      moveItem(stage.transitions, 3, -1);
    });
    expect(updated.stages[0].transitions.map((item) => item.to)).toEqual([
      'review',
      'nowhere',
      'review',
      'ended',
    ]);
  });
});

describe('derived graph', () => {
  it('derives start and transition edges, mapping ended to the end marker', () => {
    const edges = deriveEdges(body());
    expect(edges.find((edge) => edge.id === 'start')).toMatchObject({
      source: '__start',
      target: 'start',
    });
    const transition = edges.find((edge) => edge.id === 't:start:0');
    expect(transition).toMatchObject({ source: 'start', target: 'review' });
    expect(transition?.label).toBe('done');
    const ended = edges.find((edge) => edge.id === 't:start:2');
    expect(ended).toMatchObject({ source: 'start', target: '__end' });
    expect(ended?.label).toBe('approved');
  });

  it('does not draw edges to stages that do not exist', () => {
    expect(
      deriveEdges(body()).some((edge) => edge.target === 'nowhere'),
    ).toBe(false);
  });

  it('lays out every node, including stages added later', () => {
    const positions = autoLayout(body());
    expect(Object.keys(positions).sort()).toEqual(
      [START_NODE, END_NODE, 'review', 'start'].sort(),
    );
    for (const point of Object.values(positions)) {
      expect(Number.isFinite(point.x)).toBe(true);
      expect(Number.isFinite(point.y)).toBe(true);
    }
    expect(positions.review.x).toBeGreaterThan(positions.start.x);
    expect(positions[START_NODE].x).toBeLessThan(positions.start.x);
    expect(positions[END_NODE].x).toBeGreaterThan(positions.review.x);
  });
});

describe('operation names', () => {
  it('picks the first unused operation name in a stage', () => {
    expect(uniqueOperationName(body().stages[1])).toBe('operation_1');
    expect(uniqueOperationName(body().stages[0])).toBe('operation_1');

    const stage = body().stages[1];
    stage.operations.push({
      name: 'operation_1',
      display_name: '',
      description: '',
      roles: [],
      action: '',
    });
    expect(uniqueOperationName(stage)).toBe('operation_2');
  });

  it('refuses the names the platform owns', () => {
    // `validate.rs` refuses these with `reserved_operation`; all of them satisfy the shape
    // check, so only this list keeps them out of a draft.
    expect(RESERVED_OPERATION_NAMES).toEqual([
      'start',
      'accept',
      'reject',
      'retry',
      'abandon',
    ]);
    for (const name of RESERVED_OPERATION_NAMES) {
      expect(operationNameProblem(name)).toContain('reserved_operation');
    }
    // `failed` is deliberately not reserved: a workflow operation of that name wins over the
    // platform's failure operation, so the definition may declare it.
    expect(operationNameProblem('failed')).toBeNull();
    expect(operationNameProblem('operation_1')).toBeNull();
    expect(operationNameProblem('Start')).not.toBeNull();
    expect(operationNameProblem('')).not.toBeNull();
  });
  it('holds the template operation name to the same rule as the rename path', () => {
    const withRole = updateStage(body(), 'review', (stage) => {
      stage.active_roles.push('owner');
    });
    // The form writes the typed name straight into `operation.name`, so a Chinese label or a
    // platform command name would otherwise land in the AST and only be refused at publish.
    expect(() =>
      applyApprovalTemplate(withRole, 'review', {
        role: 'owner',
        operation: '批准',
        target: 'ended',
      }),
    ).toThrow('小写字母');
    expect(() =>
      applyApprovalTemplate(withRole, 'review', {
        role: 'owner',
        operation: 'retry',
        target: 'ended',
      }),
    ).toThrow('reserved_operation');
    const result = applyApprovalTemplate(withRole, 'review', {
      role: 'owner',
      operation: '',
      target: 'ended',
    });
    expect(result?.operation).toBe('review_approved');
    expect(result?.body.stages[1].operations[0].name).toBe('review_approved');
  });
});

describe('stage names', () => {
  it('marks a stored name publish refuses, and a duplicate only where it is one', () => {
    const draft = body();
    expect(stageNameProblem(draft, 'start', 'start')).toBeNull();
    // `validate.rs` (`invalid_stage_name` / `reserved_stage_name` / `duplicate_stage_name`):
    // a draft written through the API can already carry one of these, and the inspector has to
    // show it under the field that publish focuses.
    expect(stageNameProblem(draft, 'Review', 'Review')).toContain('小写字母');
    expect(stageNameProblem(draft, 'ended', 'ended')).toContain('保留');
    // The stored value of a stage that is declared twice is the duplicate; a rename candidate
    // only has to be free, because no stage carries it yet.
    draft.stages.push({ ...draft.stages[0] });
    expect(stageNameProblem(draft, 'start', 'start')).toContain('已存在');
    expect(stageNameProblem(draft, 'review', 'start')).toContain('已存在');
  });

  it('refuses a template target no stage declares', () => {
    const withRole = updateStage(body(), 'review', (stage) => {
      stage.active_roles.push('owner');
    });
    // The form keeps its select on a declared target, but every other caller is held to the rule
    // here: a `to` naming an unknown stage is `unknown_transition_stage`, and `deriveEdges` draws
    // no edge for it, so the author would only see an orphan "→ gone" row.
    expect(() =>
      applyApprovalTemplate(withRole, 'review', {
        role: 'owner',
        operation: '',
        target: 'gone',
      }),
    ).toThrow('不是已声明的 stage');
    const result = applyApprovalTemplate(withRole, 'review', {
      role: 'owner',
      operation: '',
      target: 'start',
    });
    expect(result?.body.stages[1].transitions[0].to).toBe('start');
  });
});

describe('variable names and display names', () => {
  it('refuses the words the script lexer turns into keywords', () => {
    expect(SCRIPT_RESERVED_WORDS).toContain('result');
    for (const word of SCRIPT_RESERVED_WORDS) {
      expect(variableNameProblem(word)).not.toBeNull();
    }
    // `result` keeps its own explanation: it is a built-in variable, not just a keyword.
    expect(variableNameProblem('result')).toContain('内置任务级');
    expect(variableNameProblem('event')).toContain('script_reserved_name');
  });

  it('accepts a name that only looks like a keyword', () => {
    expect(variableNameProblem('events')).toBeNull();
    expect(variableNameProblem('task_state')).toBeNull();
    expect(variableNameProblem('Event')).not.toBeNull();
    expect(variableNameProblem('')).not.toBeNull();
  });

  it('holds a display name to the publish rule', () => {
    expect(displayNameProblem('尝试次数')).toBeNull();
    expect(displayNameProblem('')).toContain('invalid_display_name');
    expect(displayNameProblem('   ')).toContain('invalid_display_name');
    expect(displayNameProblem('a'.repeat(MAX_DISPLAY_NAME_LEN))).toBeNull();
    expect(
      displayNameProblem('a'.repeat(MAX_DISPLAY_NAME_LEN + 1)),
    ).toContain('100');
  });

  it('holds a description to the same publish rule', () => {
    expect(descriptionProblem('发送给审批人')).toBeNull();
    expect(descriptionProblem('')).toContain('invalid_description');
    expect(descriptionProblem('   ')).toContain('invalid_description');
    expect(descriptionProblem('a'.repeat(MAX_DESCRIPTION_LEN))).toBeNull();
    expect(
      descriptionProblem('a'.repeat(MAX_DESCRIPTION_LEN + 1)),
    ).toContain('1000');
  });
});

describe('a draft that declares one stage name twice', () => {
  function doubled(): WorkflowBody {
    const draft = body();
    // `PUT .../draft` only checks the structure, so a definition can carry the declaration
    // `validate.rs` refuses with `duplicate_stage_name`.
    draft.stages.push({
      name: 'review',
      active_roles: [],
      vars: {},
      operations: [
        {
          name: 'approve',
          display_name: '批准',
          description: '第二份',
          roles: [],
          action: '',
        },
      ],
      events: [],
      created: [],
      transitions: [{ on: 'false', action: '', to: 'start' }],
    });
    return draft;
  }

  it('writes into the declaration the name addresses and leaves the copy alone', () => {
    const draft = doubled();
    const edited = updateStage(draft, 'review', (stage) => {
      stage.active_roles.push('owner');
      stage.transitions.push({ on: 'true', action: '', to: 'ended' });
    });
    expect(edited.stages[1].active_roles).toEqual(['owner']);
    expect(edited.stages[1].transitions.map((item) => item.to)).toEqual([
      'ended',
    ]);
    // The second declaration is untouched: one edit used to land in both copies.
    expect(edited.stages[2].active_roles).toEqual([]);
    expect(edited.stages[2].transitions.map((item) => item.to)).toEqual([
      'start',
    ]);
    // `add...` appends to the same declaration, so the row index it returns is the one the
    // caller selects.
    const [added, index] = addOperation(edited, 'review', {
      name: 'operation_1',
      display_name: '操作',
      description: '说明',
      roles: [],
      action: '',
    });
    expect(index).toBe(0);
    expect(added.stages[1].operations.map((item) => item.name)).toEqual([
      'operation_1',
    ]);
    expect(added.stages[2].operations.map((item) => item.name)).toEqual([
      'approve',
    ]);
  });

  it('renames one declaration and keeps the references that still resolve', () => {
    const renamed = renameStage(doubled(), 'review', 'qa');
    expect(renamed.stages.map((stage) => stage.name)).toEqual([
      'start',
      'qa',
      'review',
    ]);
    // `start`'s transition targets `review`, and `review` is still declared - so the reference
    // keeps naming it. Rewriting it to `qa` would silently redirect it to the renamed copy.
    expect(renamed.stages[0].transitions[0].to).toBe('review');
    // Once the last copy is renamed, references follow the name as before.
    const unique = renameStage(renamed, 'review', 'qa_2');
    expect(unique.stages[0].transitions[0].to).toBe('qa_2');
  });

  it('deletes one declaration at a time, and clears the copies nothing addresses', () => {
    const once = removeStage(doubled(), 'review');
    expect(once.stages.map((stage) => stage.name)).toEqual(['start', 'review']);
    // The addressed declaration is the one that went; the copy stays for the author to see.
    expect(once.stages[1].operations.map((item) => item.name)).toEqual([
      'approve',
    ]);
    const twice = removeStage(once, 'review');
    expect(twice.stages.map((stage) => stage.name)).toEqual(['start']);
    // `initial_stage` follows the name, so it is cleared only once no copy answers to it.
    const withInitial = { ...doubled(), initial_stage: 'review' };
    const keptInitial = removeStage(withInitial, 'review');
    expect(keptInitial.initial_stage).toBe('review');
    expect(removeStage(keptInitial, 'review').initial_stage).toBeNull();
    // The repair path: keep the declaration the canvas and the panel address, drop the rest.
    const cleared = removeStageCopies(doubled(), 'review');
    expect(cleared.stages.map((stage) => stage.name)).toEqual(['start', 'review']);
    expect(cleared.stages[1].operations).toEqual([]);
    // One node per name on the canvas and one row in the stage list.
    expect(declaredStages(doubled()).map((stage) => stage.name)).toEqual([
      'start',
      'review',
    ]);
  });

  it('keeps a reference a copy of a name holds, because that copy can become the addressed one', () => {
    // The copy carries `transition.to = 'start'`, an `active_roles` entry and an operation with
    // that role, while the addressed `review` - the declaration the canvas, the panel and every
    // `Selection` address - has none of them. That is not dead content: `renameStage` of the
    // addressed declaration keeps the name (and with it the reference) while a copy still declares
    // it, and `removeStage` removes the addressed declaration only - so from either moment the
    // copy is the declaration `review` addresses and its target is live. Leaving the copy out of
    // the enumeration let the author delete a stage that copy already pointed at, and the dangling
    // target only surfaced later as `unknown_transition_stage` / `unknown_role` on publish.
    const draft = doubled();
    draft.stages[2].active_roles = ['owner'];
    draft.stages[2].operations[0].roles = ['owner'];
    // The copy's references block the delete, and the item says where they are - not a link, since
    // no selection reaches a copy's rows.
    expect(stageIncomingReferences(draft, 'start')).toEqual([
      {
        kind: 'declaration',
        label: 'review 的第 2 份同名声明的转移 1',
        stage: 'review',
      },
    ]);
    expect(roleReferenceTargets(draft, 'owner')).toEqual([
      {
        kind: 'field',
        label: 'start 的 active_roles',
        selection: { kind: 'stage', stage: 'start' },
      },
      {
        kind: 'field',
        label: 'start 的操作 finish',
        selection: { kind: 'operation', stage: 'start', index: 0 },
      },
      {
        kind: 'declaration',
        label: 'review 的第 2 份同名声明的 active_roles',
        stage: 'review',
      },
      {
        kind: 'declaration',
        label: 'review 的第 2 份同名声明的操作 approve',
        stage: 'review',
      },
    ]);
  });

  it('addresses the copy once the first declaration is renamed or deleted', () => {
    const draft = doubled();
    // Renaming the addressed `review` rewrites no reference - `review` still names the copy - so
    // the copy's target is now the one the addressed declaration carries.
    const renamed = renameStage(draft, 'review', 'qa');
    expect(renamed.stages.map((stage) => stage.name)).toEqual([
      'start',
      'qa',
      'review',
    ]);
    expect(stageIncomingReferences(renamed, 'start')).toEqual([
      {
        kind: 'field',
        label: 'review 的转移 1',
        selection: { kind: 'transition', stage: 'review', index: 0 },
      },
    ]);
    // Deleting the addressed declaration leaves the copy in its place, with the same consequence.
    expect(
      stageIncomingReferences(removeStage(draft, 'review'), 'start'),
    ).toEqual([
      {
        kind: 'field',
        label: 'review 的转移 1',
        selection: { kind: 'transition', stage: 'review', index: 0 },
      },
    ]);
    // Clearing the copies releases the guard: the reference goes away with the copy.
    expect(
      stageIncomingReferences(removeStageCopies(draft, 'review'), 'start'),
    ).toEqual([]);
  });

  it('lists what the copies carry and the delete guards they hold', () => {
    const draft = doubled();
    draft.stages[2].active_roles = ['owner'];
    draft.stages[2].operations[0].roles = ['owner'];
    draft.stages[2].vars.approved = { type: 'bool', display_name: '已批准' };
    // Clearing the copies is the repair path a delete guard points at, so the notice has to say
    // what disappears with them and which blocked delete it releases - a declaration count alone
    // asked the author to delete rows nothing displayed. Each row carries the object it blocks,
    // because the label is worded for the blocked object's scope and cannot identify it.
    expect(stageCopySummary(draft, 'review')).toEqual({
      count: 2,
      contents: [
        '第 2 份同名声明：1 个操作、1 条转移、1 个 stage 变量、1 个 active role',
      ],
      references: [
        {
          blocked: { kind: 'stage', name: 'start' },
          label: 'review 的第 2 份同名声明的转移 1',
        },
        {
          blocked: { kind: 'role', name: 'owner' },
          label: 'review 的第 2 份同名声明的 active_roles',
        },
        {
          blocked: { kind: 'role', name: 'owner' },
          label: 'review 的第 2 份同名声明的操作 approve',
        },
      ],
    });
    // The rows are the guard items the delete guards print, with the blocked object added: the two
    // enumerations cannot word one field two ways or disagree about which references a copy holds.
    const guards = [
      ...stageIncomingReferences(draft, 'start'),
      ...roleReferenceTargets(draft, 'owner'),
    ].filter((target) => target.kind === 'declaration');
    expect(
      stageCopySummary(draft, 'review').references.map((row) => row.label),
    ).toEqual(guards.map((target) => target.label));
    // Only the extra declarations are listed, and the guards are released with them.
    expect(stageCopySummary(removeStageCopies(draft, 'review'), 'review')).toEqual(
      { count: 1, contents: [], references: [] },
    );
  });

  it('names the object each held guard blocks, so one report cannot repeat a row', () => {
    // The label is scoped to the blocked object: `roleReferenceTargets` words every `active_roles`
    // entry of the copy the same way, so a report built from labels alone listed the same text
    // twice and the author could not see which role the removal frees (`Inspector.tsx` prints the
    // blocked name in front of the label).
    const draft = doubled();
    draft.roles.push({ name: 'qa', kind: 'human', assignment: 'acceptor' });
    draft.stages[2].active_roles = ['owner', 'qa'];
    const rows = stageCopySummary(draft, 'review').references;
    expect(rows).toEqual([
      {
        blocked: { kind: 'stage', name: 'start' },
        label: 'review 的第 2 份同名声明的转移 1',
      },
      {
        blocked: { kind: 'role', name: 'owner' },
        label: 'review 的第 2 份同名声明的 active_roles',
      },
      {
        blocked: { kind: 'role', name: 'qa' },
        label: 'review 的第 2 份同名声明的 active_roles',
      },
    ]);
    // The two role rows are the same field of the same declaration, so their labels are identical;
    // what tells them apart is the role they block.
    const roles = rows.filter((row) => row.blocked.kind === 'role');
    expect(new Set(roles.map((row) => row.label)).size).toBe(1);
    expect(roles.map((row) => row.blocked.name)).toEqual(['owner', 'qa']);
  });

  it('counts the stage targets of a copy as content, with the stage they enter', () => {
    // `removeStageCopies` deletes `reject_to` / `retry_to` with the copy, and the guard that sends
    // the author to this notice can be exactly one of them (`stageIncomingReferences`): a copy
    // that carries only `reject_to` used to read "没有内容" while the same notice listed its
    // reject_to as blocking `start`'s delete.
    const draft = doubled();
    draft.stages[2].reject_to = 'start';
    draft.stages[2].transitions = [];
    const summary = stageCopySummary(draft, 'review');
    expect(summary.contents).toEqual([
      '第 2 份同名声明：1 个操作、reject_to → start',
    ]);
    expect(summary.references).toEqual([
      {
        blocked: { kind: 'stage', name: 'start' },
        label: 'review 的第 2 份同名声明的 reject_to（reject 时进入的 stage）',
      },
    ]);
    // The same for `retry_to`, and both names are listed when both are set.
    draft.stages[2].retry_to = 'start';
    expect(stageCopySummary(draft, 'review').contents).toEqual([
      '第 2 份同名声明：1 个操作、reject_to → start、retry_to → start',
    ]);
    expect(
      stageCopySummary(draft, 'review').references.map((row) => row.label),
    ).toEqual([
      'review 的第 2 份同名声明的 reject_to（reject 时进入的 stage）',
      'review 的第 2 份同名声明的 retry_to（retry 时进入的 stage）',
    ]);
    // A copy with nothing in it is the only one that reads "没有内容".
    draft.stages[2].operations = [];
    draft.stages[2].reject_to = null;
    draft.stages[2].retry_to = null;
    expect(stageCopySummary(draft, 'review')).toEqual({
      count: 2,
      contents: ['第 2 份同名声明：没有内容'],
      references: [],
    });
  });

  it('counts a blank stage target as content, because publish refuses it', () => {
    // A blank value is a carried value, not an unset one: the field shows it as it is
    // (`StageTargetField`), publish refuses it with `unknown_reject_stage` / `unknown_retry_stage`
    // (`/docs` 12.5.1), and `removeStageCopies` deletes it with the copy. Folding it into "unset"
    // made the only list of what gets deleted report the copy as "没有内容".
    const draft = doubled();
    draft.stages[2].operations = [];
    draft.stages[2].transitions = [];
    draft.stages[2].reject_to = '';
    expect(stageCopySummary(draft, 'review').contents).toEqual([
      '第 2 份同名声明：reject_to → ""（空字符串或纯空白）',
    ]);
    // The row shows the value the draft carries, so a whitespace-only target stays readable.
    draft.stages[2].reject_to = '  ';
    expect(stageCopySummary(draft, 'review').contents).toEqual([
      '第 2 份同名声明：reject_to → "  "（空字符串或纯空白）',
    ]);
    // `null` / `undefined` is the only unset form: that is the one with nothing to delete.
    draft.stages[2].reject_to = null;
    expect(stageCopySummary(draft, 'review').contents).toEqual([
      '第 2 份同名声明：没有内容',
    ]);
  });

  it('lists every field of a stage for the delete confirmation', () => {
    // Both destructive deletes drop the same fields, so both list them from `stageContents`.
    // Counting only operations / events / created / transitions let a stage that carries stage
    // variables, active roles and a stage target read as empty - and the delete then ran without
    // any confirmation, silently dropping all of them.
    const stage = body().stages[0];
    stage.operations = [];
    stage.events = [];
    stage.created = [];
    stage.transitions = [];
    stage.active_roles = ['owner'];
    stage.reject_to = 'review';
    expect(stageContents(stage)).toEqual([
      '1 个 stage 变量',
      '1 个 active role',
      'reject_to → review',
    ]);
    // The same list the "同名声明" notice prints for a copy.
    const draft = doubled();
    draft.stages[2].operations = [];
    draft.stages[2].transitions = [];
    draft.stages[2].active_roles = ['owner'];
    draft.stages[2].vars.approved = { type: 'bool', display_name: '已批准' };
    expect(stageCopySummary(draft, 'review').contents).toEqual([
      `第 2 份同名声明：${stageContents(draft.stages[2]).join('、')}`,
    ]);
  });

  it('draws the transitions of the declaration the canvas shows, once per name', () => {
    const draft = doubled();
    // The addressed copy gets two transitions, so the copy's single `to: start` would collide on
    // `t:review:0` - React Flow keys edges by id - and a second label would sit on the one node
    // named `review` with the key of the first copy's row.
    draft.stages[1].transitions.push(
      { on: 'approved', action: '', to: 'ended' },
      { on: 'again', action: '', to: 'start' },
    );
    const edges = deriveEdges(draft);
    expect(
      edges.filter((edge) => edge.source === 'review').map((edge) => edge.target),
    ).toEqual([END_NODE, 'start']);
    expect(new Set(edges.map((edge) => edge.id)).size).toBe(edges.length);
    // The copy alone draws nothing: `review`'s addressed declaration has no transition.
    expect(
      deriveEdges(doubled()).filter((edge) => edge.source === 'review'),
    ).toEqual([]);
  });
});

describe('the active roles a draft carries', () => {
  it('offers each name once, so no select shows one choice twice', () => {
    // The template form generates from a name, and `duplicate_active_role` is exactly the state
    // the panel marks - two options with the same `value` and the same React key are one choice.
    const stage = { ...body().stages[1], active_roles: ['owner', 'ghost', 'owner'] };
    expect(activeRoleNames(stage)).toEqual(['owner', 'ghost']);
  });

  it('lists each name once with what publish refuses about it', () => {
    const draft = body();
    const stage = draft.stages[1];
    // `validate.rs` reports `unknown_role` per occurrence (positions 0 and 1) plus
    // `duplicate_active_role` for the repeating entry, and `duplicate_active_role` for the
    // repeated `owner` - but the panel has one removal per name.
    expect(
      activeRoleProblems(
        { ...stage, active_roles: ['ghost', 'ghost', 'owner', 'owner'] },
        draft.roles,
      ),
    ).toEqual([
      { name: 'ghost', count: 2, unknown: true, repeated: true },
      { name: 'owner', count: 2, unknown: false, repeated: true },
    ]);
    expect(
      activeRoleProblems({ ...stage, active_roles: ['ghost'] }, draft.roles),
    ).toEqual([
      { name: 'ghost', count: 1, unknown: true, repeated: false },
    ]);
    expect(
      activeRoleProblems({ ...stage, active_roles: ['owner'] }, draft.roles),
    ).toEqual([]);
  });
});

describe('operation names inside a stage', () => {
  it('marks the repeating declaration and refuses a rename onto a taken name', () => {
    const draft = body();
    const stage = draft.stages[1];
    stage.operations.push(
      {
        name: 'approve',
        display_name: '批准',
        description: '',
        roles: [],
        action: '',
      },
      {
        name: 'approve',
        display_name: '批准',
        description: '',
        roles: [],
        action: '',
      },
    );
    // `validate.rs` reports `duplicate_operation` on the declaration that repeats an earlier
    // one, so the first row stays clean and the second one is marked in place.
    expect(operationNameInStageProblem(stage, 'approve', 0)).toBeNull();
    expect(operationNameInStageProblem(stage, 'approve', 1)).toContain(
      'duplicate_operation',
    );
    // A rename candidate is a duplicate as soon as any other row carries it.
    expect(operationNameInStageProblem(stage, 'approve')).toContain(
      'duplicate_operation',
    );
    expect(operationNameInStageProblem(stage, 'operation_1')).toBeNull();
    expect(operationNameInStageProblem(stage, 'retry')).toContain(
      'reserved_operation',
    );
  });
});
