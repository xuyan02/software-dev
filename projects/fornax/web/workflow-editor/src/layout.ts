import dagre from '@dagrejs/dagre';
import { END_NODE, START_NODE, deriveEdges } from './model';
import type { WorkflowBody, WorkflowLayout } from './types';

export const STAGE_WIDTH = 300;
export const STAGE_HEIGHT = 44;
export const MARKER_WIDTH = 140;
export const MARKER_HEIGHT = 32;

interface Point {
  x: number;
  y: number;
}

/** Whether two nodes drawn at these points would cover each other. */
function overlaps(one: Point, other: Point): boolean {
  return (
    Math.abs(one.x - other.x) < STAGE_WIDTH &&
    Math.abs(one.y - other.y) < STAGE_HEIGHT
  );
}

/**
 * The first point at or below `preferred` that no other layout key already holds.
 *
 * Two keys holding the same point draw two cards exactly on top of each other - the later one
 * covers the earlier, and neither can be grabbed (a click always hits the top card). Every node
 * has to have a place of its own, so a point that is taken is stepped down by one row.
 */
function clearOf(
  positions: Record<string, Point>,
  name: string,
  preferred: Point,
): Point {
  const taken = Object.entries(positions)
    .filter(([key]) => key !== name)
    .map(([, point]) => point);
  const point = { ...preferred };
  while (taken.some((other) => overlaps(other, point))) {
    point.y += STAGE_HEIGHT + 24;
  }
  return point;
}

/**
 * The layout after the stage a name addresses was renamed from `from` to `to`, or `null` when the
 * layout holds no point for `from` (nothing to move).
 *
 * A rename does not move the graph (doc §13.2), so the renamed stage keeps the point the old key
 * held: `from`'s point becomes `to`'s, and `from` is dropped once no stage carries the name any
 * more - that is the condition `renameStage` uses to rewrite the references, so the key follows
 * the name exactly when the name did.
 *
 * A name is not a unique key. When a second declaration still carries `from`, `renameStage` keeps
 * the name and this layout has to keep the key too - a stage without a point is drawn at (0, 0),
 * on top of the Start/End markers - but the copy cannot also keep the point: it would be drawn
 * exactly on the renamed card. The renamed card is the one the author is looking at, so the copy
 * is the one that moves, to the point the layout computes for it (a node the layout does not know
 * yet is laid out, doc §11.4) or to the next free row when that point is taken.
 */
export function layoutAfterRename(
  body: WorkflowBody,
  positions: Record<string, Point>,
  from: string,
  to: string,
): Record<string, Point> | null {
  const point = positions[from];
  if (!point) return null;
  const next: Record<string, Point> = { ...positions, [to]: point };
  if (!body.stages.some((stage) => stage.name === from)) {
    delete next[from];
    return next;
  }
  const computed = autoLayout(body)[from] ?? {
    x: point.x,
    y: point.y + STAGE_HEIGHT + 24,
  };
  next[from] = clearOf(next, from, computed);
  return next;
}

/**
 * Runs dagre left-to-right over the derived graph and returns positions for
 * every canvas node, including the Start and End markers.
 */
export function autoLayout(body: WorkflowBody): Record<string, Point> {
  const graph = new dagre.graphlib.Graph();
  graph.setGraph({ rankdir: 'LR', nodesep: 48, ranksep: 96 });
  graph.setDefaultEdgeLabel(() => ({}));
  graph.setNode(START_NODE, { width: MARKER_WIDTH, height: MARKER_HEIGHT });
  graph.setNode(END_NODE, { width: MARKER_WIDTH, height: MARKER_HEIGHT });
  for (const stage of body.stages) {
    graph.setNode(stage.name, {
      width: STAGE_WIDTH,
      height: STAGE_HEIGHT,
    });
  }
  for (const edge of deriveEdges(body)) {
    if (edge.source !== edge.target) graph.setEdge(edge.source, edge.target);
  }
  dagre.layout(graph);

  const positions: Record<string, Point> = {};
  for (const stage of body.stages) {
    const node = graph.node(stage.name) as { x: number; y: number } | undefined;
    if (!node) continue;
    positions[stage.name] = {
      x: Math.round(node.x - STAGE_WIDTH / 2),
      y: Math.round(node.y - STAGE_HEIGHT / 2),
    };
  }
  // Dagre also ranks the markers, but their spacing is determined by the
  // stage grid so a disconnected End does not land on the origin.
  const markers = derivedMarkerPositions(body, positions);
  positions[START_NODE] = markers.start;
  positions[END_NODE] = markers.end;
  return positions;
}

function derivedMarkerPositions(
  body: WorkflowBody,
  positions: Record<string, Point>,
): { start: Point; end: Point } {
  const stagePoints = body.stages
    .map((stage) => positions[stage.name])
    .filter((point): point is Point => point !== undefined);
  if (stagePoints.length === 0) {
    return { start: { x: 0, y: 120 }, end: { x: 640, y: 120 } };
  }
  const minX = Math.min(...stagePoints.map((point) => point.x));
  const maxX = Math.max(...stagePoints.map((point) => point.x));
  const averageY =
    stagePoints.reduce((sum, point) => sum + point.y, 0) / stagePoints.length;
  const initial = body.stages.find(
    (stage) => stage.name === body.initial_stage,
  );
  const initialPoint = initial ? positions[initial.name] : undefined;
  return {
    start: { x: minX - 220, y: (initialPoint?.y ?? averageY) + 40 },
    end: { x: maxX + STAGE_WIDTH + 160, y: averageY + 40 },
  };
}

/**
 * Resolves the Start/End marker positions from the shared layout. When a
 * layout predates movable markers, both fall back to a deterministic anchor
 * derived from the stage positions.
 */
export function markerPositions(
  body: WorkflowBody,
  positions: Record<string, Point>,
): { start: Point; end: Point } {
  const storedStart = positions[START_NODE];
  const storedEnd = positions[END_NODE];
  if (storedStart && storedEnd) {
    return { start: storedStart, end: storedEnd };
  }
  const derived = derivedMarkerPositions(body, positions);
  return {
    start: storedStart ?? derived.start,
    end: storedEnd ?? derived.end,
  };
}

/**
 * Merges the persisted layout with computed positions for stages the layout
 * does not know about yet (new stages are laid out automatically).
 */
export function mergePositions(
  body: WorkflowBody,
  layout: WorkflowLayout,
): Record<string, Point> {
  const missingStages = body.stages
    .filter((stage) => !layout.positions[stage.name])
    .map((stage) => stage.name);
  const positions: Record<string, Point> = { ...layout.positions };
  if (missingStages.length > 0) {
    const computed = autoLayout(body);
    for (const name of missingStages) {
      const point = computed[name];
      if (point) positions[name] = point;
    }
  }
  // Marker defaults follow the resolved stage layout, which may include
  // positions from an older draft rather than a fresh dagre run.
  const derived = derivedMarkerPositions(body, positions);
  if (!positions[START_NODE]) positions[START_NODE] = derived.start;
  if (!positions[END_NODE]) positions[END_NODE] = derived.end;
  return positions;
}
