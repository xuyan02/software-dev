import { describe, expect, it } from 'vitest';
import {
  STAGE_HEIGHT,
  STAGE_WIDTH,
  autoLayout,
  layoutAfterRename,
  markerPositions,
  mergePositions,
} from './layout';
import { END_NODE, START_NODE, renameStage } from './model';
import type { WorkflowBody } from './types';

function body(): WorkflowBody {
  return {
    schema_version: 1,
    roles: [],
    vars: {},
    initial_stage: 'draft',
    stages: [
      {
        name: 'draft',
        active_roles: [],
        vars: {},
        operations: [],
        events: [],
        created: [],
        transitions: [{ on: 'true', action: '', to: 'review' }],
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

describe('layout nodes', () => {
  it('auto layout places stages and both markers', () => {
    const positions = autoLayout(body());
    expect(Object.keys(positions).sort()).toEqual(
      ['draft', 'review', START_NODE, END_NODE].sort(),
    );
    expect(positions[START_NODE].x).toBeLessThan(positions.draft.x);
    expect(positions[END_NODE].x).toBeGreaterThan(positions.review.x);
  });

  it('adds default marker positions when the stored layout predates them', () => {
    const positions = mergePositions(body(), {
      positions: {
        draft: { x: 80, y: 120 },
        review: { x: 460, y: 120 },
      },
    });
    expect(positions.draft).toEqual({ x: 80, y: 120 });
    expect(positions[START_NODE]).toEqual({ x: 80 - 220, y: 160 });
    expect(positions[END_NODE]).toEqual({ x: 460 + 300 + 160, y: 160 });
  });

  it('keeps stored marker positions instead of recomputing them', () => {
    const positions = mergePositions(body(), {
      positions: {
        draft: { x: 80, y: 120 },
        review: { x: 460, y: 120 },
        [START_NODE]: { x: 1, y: 2 },
        [END_NODE]: { x: 3, y: 4 },
      },
    });
    expect(positions[START_NODE]).toEqual({ x: 1, y: 2 });
    expect(positions[END_NODE]).toEqual({ x: 3, y: 4 });
  });

  it('moving a stage leaves marker positions unchanged', () => {
    const positions = mergePositions(body(), {
      positions: {
        draft: { x: 80, y: 120 },
        review: { x: 460, y: 120 },
        [START_NODE]: { x: 1, y: 2 },
        [END_NODE]: { x: 3, y: 4 },
      },
    });
    const before = markerPositions(body(), positions);
    positions.draft = { x: 1200, y: 900 };
    const after = markerPositions(body(), positions);
    expect(after).toEqual(before);
  });
});

describe('the layout after a stage rename', () => {
  /** One name declared twice: `PUT .../draft` only checks the structure. */
  function doubled(): WorkflowBody {
    const draft = body();
    draft.stages.push(structuredClone(draft.stages[1]));
    return draft;
  }

  function stored(): Record<string, { x: number; y: number }> {
    return {
      draft: { x: 80, y: 120 },
      review: { x: 460, y: 120 },
      [START_NODE]: { x: -140, y: 160 },
      [END_NODE]: { x: 920, y: 160 },
    };
  }

  it('moves the key with the name once no stage carries the old one', () => {
    const renamed = renameStage(body(), 'review', 'qa');
    const before = stored();
    const next = layoutAfterRename(renamed, before, 'review', 'qa');
    expect(next).not.toBeNull();
    expect(next!.qa).toEqual(before.review);
    expect(next!.review).toBeUndefined();
    // §13.2: a rename does not re-layout the graph, so no other node moves.
    expect(next!.draft).toEqual(before.draft);
    expect(next![START_NODE]).toEqual(before[START_NODE]);
    expect(next![END_NODE]).toEqual(before[END_NODE]);
  });

  it('gives the copy that keeps the name a point of its own', () => {
    // `renameStage` keeps `review` while the copy carries it, so the key has to stay (a stage
    // without a point is drawn at (0, 0), on top of the markers) - but two keys holding one
    // point draw two cards exactly on top of each other, and neither can be grabbed.
    const renamed = renameStage(doubled(), 'review', 'qa');
    const before = stored();
    const next = layoutAfterRename(renamed, before, 'review', 'qa')!;
    expect(next.qa).toEqual(before.review);
    expect(next.review).toBeDefined();
    expect(next.review).not.toEqual(next.qa);
    // Neither card covers the other.
    expect(
      Math.abs(next.review.x - next.qa.x) >= STAGE_WIDTH ||
        Math.abs(next.review.y - next.qa.y) >= STAGE_HEIGHT,
    ).toBe(true);
    expect(next.draft).toEqual(before.draft);
  });

  it('has nothing to move when the layout knows no point for the old name', () => {
    expect(layoutAfterRename(body(), {}, 'review', 'qa')).toBeNull();
  });
});
