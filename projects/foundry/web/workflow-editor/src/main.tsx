import '@xyflow/react/dist/style.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { Editor, BASE } from './Editor';
import { VersionView } from './VersionView';
import './styles.css';

function segments(): string[] {
  const path = window.location.pathname;
  const rest = path.startsWith(BASE) ? path.slice(BASE.length) : path;
  // `decodeURIComponent` throws on a segment that is not valid percent-encoding
  // (`/workflows/editor/wf_abc%2`, a `%` another tool left unescaped). `segments()` runs while
  // `App` renders and there is no error boundary, so a throw blanks the whole SPA instead of
  // reaching the "no such page" answer below; an unreadable segment is that page.
  return rest
    .split('/')
    .filter(Boolean)
    .map((segment) => {
      try {
        return decodeURIComponent(segment);
      } catch {
        return null;
      }
    })
    .filter((segment): segment is string => segment !== null);
}

function App() {
  const parts = segments();
  if (parts.length === 1) {
    return <Editor workflow={parts[0]} />;
  }
  if (parts.length === 3 && parts[1] === 'versions') {
    const version = Number(parts[2]);
    if (Number.isInteger(version) && version > 0) {
      return <VersionView workflow={parts[0]} version={version} />;
    }
  }
  return (
    <div className="full-screen">
      <p>没有这个页面。</p>
      <a href="/workflows">返回流程列表</a>
    </div>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
