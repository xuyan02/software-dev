import '@xyflow/react/dist/style.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { Editor } from './Editor';
import { BASE } from './routes';
import { VersionView } from './VersionView';
import './styles.css';

function segments(): string[] | null {
  const path = window.location.pathname;
  const rest = path.startsWith(BASE) ? path.slice(BASE.length) : path;
  // `decodeURIComponent` throws on a segment that is not valid percent-encoding
  // (`/workflows/editor/wf_abc%2`, a `%` another tool left unescaped). `segments()` runs while
  // `App` renders and there is no error boundary, so a throw would blank the whole SPA.
  // An unreadable segment invalidates the whole path rather than being dropped: dropping it
  // would shift the remaining segments and open a different workflow's editor.
  const parts: string[] = [];
  for (const segment of rest.split('/').filter(Boolean)) {
    try {
      parts.push(decodeURIComponent(segment));
    } catch {
      return null;
    }
  }
  return parts;
}

function NoSuchPage() {
  return (
    <div className="full-screen">
      <p>没有这个页面。</p>
      <a href="/workflows">返回流程列表</a>
    </div>
  );
}

function App() {
  const parts = segments();
  if (parts === null) {
    return <NoSuchPage />;
  }
  if (parts.length === 1) {
    return <Editor workflow={parts[0]} />;
  }
  // The version is a positive decimal integer; `Number()` alone would also accept
  // `1e3`, `0x2` and padded values, turning `/versions/1e3` into a request for version 1000.
  if (parts.length === 3 && parts[1] === 'versions' && /^\d+$/.test(parts[2])) {
    const version = Number(parts[2]);
    if (version > 0) {
      return <VersionView workflow={parts[0]} version={version} />;
    }
  }
  return <NoSuchPage />;
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
