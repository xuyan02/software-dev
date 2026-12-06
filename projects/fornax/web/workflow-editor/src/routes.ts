// Where the editor lives.
//
// `BASE` is the path the SPA is mounted at (`import.meta.env.BASE_URL`). The
// routes below are the only places that know how the editor's own pages are
// spelled, so the read-only version page does not have to import the draft
// editor just to learn the prefix, and a route change is one edit.

export const BASE = import.meta.env.BASE_URL;

/** The editor page for one workflow. */
export function editorPath(workflow: string): string {
  return `${BASE}${encodeURIComponent(workflow)}`;
}

/** The read-only page for one published version. */
export function versionPath(workflow: string, version: number): string {
  return `${editorPath(workflow)}/versions/${version}`;
}

/** The platform pages the editor links back to. */
export const WORKFLOWS_PATH = '/workflows';
export const LOGIN_PATH = '/login';
