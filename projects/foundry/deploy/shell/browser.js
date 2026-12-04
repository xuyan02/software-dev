#!/usr/bin/env node
// Fixed Playwright harness used by the Foundry `browser` tool.
// Usage: foundry-browser '<json array of actions>'
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');

const ARTIFACT_DIR = '/tmp/foundry-artifacts';
// One call is bounded, and so is what it leaves behind: a model that asks for a
// hundred actions or a hundred screenshots would otherwise fill the capsule's
// `/tmp` (a host bind mount with no quota) and blow the shell's idle timeout
// with nothing to show for it.
const MAX_ACTIONS = 64;
const MAX_SCREENSHOTS = 24;
const MAX_SELECTOR = 2048;
const MAX_URL = 8192;

function readActions() {
  // The action list is a structured input and can easily be longer than one
  // `execve` argument allows (128 KiB on Linux), so it comes from stdin when it
  // is not given on the command line: `foundry-browser < actions.json`.
  const inline = process.argv[2];
  const text = inline === undefined ? fs.readFileSync(0, 'utf8') : inline;
  return JSON.parse(text || '[]');
}

function requireString(action, field, limit) {
  const value = action[field];
  if (typeof value !== 'string' || value.length === 0) {
    throw new Error(`action ${action.type} needs a non-empty "${field}"`);
  }
  if (value.length > limit) {
    throw new Error(`action ${action.type} has a "${field}" longer than ${limit} characters`);
  }
  return value;
}

function safeName(name, fallback) {
  const value = (name || fallback).replace(/[^A-Za-z0-9._-]/g, '-');
  return value || fallback;
}

(async () => {
  const actions = readActions();
  if (!Array.isArray(actions) || actions.length === 0) {
    throw new Error('actions must be a non-empty array');
  }
  if (actions.length > MAX_ACTIONS) {
    throw new Error(`too many actions: ${actions.length} > ${MAX_ACTIONS}`);
  }
  fs.mkdirSync(ARTIFACT_DIR, { recursive: true });
  const browser = await chromium.launch({
    headless: true,
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const output = [];
  const screenshots = [];
  let shotIndex = 0;
  try {
    for (const [index, action] of actions.entries()) {
      switch (action.type) {
        case 'goto': {
          const url = requireString(action, 'url', MAX_URL);
          await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 30000 });
          await page.waitForTimeout(200);
          output.push(`goto ${url}`);
          break;
        }
        case 'click': {
          const selector = requireString(action, 'selector', MAX_SELECTOR);
          await page.click(selector, { timeout: 15000 });
          output.push(`click ${selector}`);
          break;
        }
        case 'fill': {
          const selector = requireString(action, 'selector', MAX_SELECTOR);
          await page.fill(selector, action.value || '', { timeout: 15000 });
          output.push(`fill ${selector}`);
          break;
        }
        case 'press': {
          const key = requireString(action, 'key', 64);
          if (action.selector) {
            const selector = requireString(action, 'selector', MAX_SELECTOR);
            await page.press(selector, key, { timeout: 15000 });
            output.push(`press ${key} on ${selector}`);
          } else {
            await page.keyboard.press(key);
            output.push(`press ${key}`);
          }
          break;
        }
        case 'wait': {
          const ms = Math.min(Math.max(Number(action.ms || 500), 0), 60000);
          await page.waitForTimeout(ms);
          output.push(`wait ${ms}ms`);
          break;
        }
        case 'text': {
          const selector = action.selector ? requireString(action, 'selector', MAX_SELECTOR) : 'body';
          const text = (await page.textContent(selector, { timeout: 15000 })) || '';
          output.push(`text ${selector}:\n${text.slice(0, 8000)}`);
          break;
        }
        case 'screenshot': {
          shotIndex += 1;
          const name = safeName(action.name, `screenshot-${shotIndex}`) + '.png';
          const file = path.join(ARTIFACT_DIR, name);
          await page.screenshot({ path: file, fullPage: false });
          screenshots.push(file);
          output.push(`screenshot ${file}`);
          // The capsule keeps its own `/tmp` between calls and across tasks, so the
          // newest shots are kept and the rest are removed: a harness that only ever
          // writes fills the disk of whatever it runs in.
          while (screenshots.length > MAX_SCREENSHOTS) {
            const old = screenshots.shift();
            try {
              fs.unlinkSync(old);
            } catch {
              // A file already gone is not a failure of this call.
            }
          }
          break;
        }
        default:
          throw new Error(`unknown action type: ${action.type}`);
      }
      // One line per finished action: the shell that runs this harness gives up
      // after five minutes without output, and a multi-step call is otherwise
      // silent until the last action, which would throw away every result -
      // including the paths of screenshots that were already written.
      process.stderr.write(`[${index + 1}/${actions.length}] ${action.type} done\n`);
    }
  } finally {
    await browser.close();
  }
  process.stdout.write(JSON.stringify({ output, screenshots }));
})().catch((error) => {
  process.stderr.write(String(error && error.stack ? error.stack : error));
  process.exit(1);
});
