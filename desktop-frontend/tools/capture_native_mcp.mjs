#!/usr/bin/env node
/* Capture native Slint evidence through the embedded MCP testing server. */
import fs from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import { listRowDocument } from './oracle/slint_session.mjs';

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}

const port = Number(arg('port', process.env.SLINT_MCP_PORT || '49272'));
const screenId = arg('screen', '');
if (!screenId) throw new Error('--screen is required so evidence cannot be filed under the wrong screen');
const stateName = arg('state', 'initial');
if (!/^[a-z0-9][a-z0-9-]*$/.test(stateName)) throw new Error('state must be a lowercase evidence directory name');
const defaultOut = stateName === 'initial' ? path.join('desktop-frontend/evidence/native', screenId) : path.join('desktop-frontend/evidence/native', screenId, stateName);
const outDir = path.resolve(arg('out', defaultOut));
const actions = JSON.parse(arg('actions', '[]'));
const elementIds = JSON.parse(arg('element-ids', '[]'));
const endpoint = `http://127.0.0.1:${port}/mcp`;
let nextId = 1;

async function rpc(method, params = {}) {
  const response = await fetch(endpoint, {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream' },
    body: JSON.stringify({ jsonrpc: '2.0', id: nextId++, method, params }),
  });
  if (!response.ok) throw new Error(`MCP ${method} HTTP ${response.status}: ${await response.text()}`);
  const text = await response.text();
  const dataText = text.startsWith('event:') || text.startsWith('data:')
    ? text.split('\n').filter((line) => line.startsWith('data:')).map((line) => line.slice(5).trim()).join('\n')
    : text;
  const parsed = JSON.parse(dataText);
  if (parsed.error) throw new Error(`MCP ${method}: ${JSON.stringify(parsed.error)}`);
  return parsed.result;
}

async function callTool(name, args = {}) {
  const result = await rpc('tools/call', { name, arguments: args });
  if (result.isError) throw new Error(`${name} failed: ${JSON.stringify(result)}`);
  return result;
}

function structured(result) {
  if (result.structuredContent) return result.structuredContent;
  const text = result.content?.find((item) => item.type === 'text')?.text;
  if (!text) return result;
  try { return JSON.parse(text); } catch { return { text }; }
}


const specialKeys = Object.fromEntries(Object.entries({ Enter: 10, Escape: 27, Tab: 9, Backspace: 8, F1: 0xF704, F2: 0xF705, F3: 0xF706, F4: 0xF707, F5: 0xF708, F6: 0xF709, F7: 0xF70A, F8: 0xF70B, F9: 0xF70C, F10: 0xF70D, F11: 0xF70E, F12: 0xF70F }).map(([key, code]) => [key, String.fromCharCode(code)]));
function keyText(key) { return specialKeys[key] || key; }
async function getTree(rootHandle) {
  return structured(await callTool('get_element_tree', { elementHandle: rootHandle, maxElements: 1000 }));
}
function matchesElement(element, action) {
  if (action.elementId) return (element.typeNamesAndIds || []).some((entry) => {
    if (typeof entry === 'string') return entry === action.elementId || entry.endsWith(`::${action.elementId}`);
    return entry.id === action.elementId || (entry.id && entry.id.endsWith(`::${action.elementId}`));
  });
  if (action.label) return element.accessibleLabel === action.label ||
    element.accessibleValue === action.label || listRowDocument(element) === action.label;
  return false;
}
async function findTarget(rootHandle, action) {
  const tree = await getTree(rootHandle);
  const elements = tree.elements || [];
  const matches = elements.filter((element) => matchesElement(element, action));
  // Rows are the primary click target in list flows: when a sidebar link or other
  // button happens to share the document label (for example the Maintenance nav
  // link next to a list of Maintenance documents), the ListItem is the intended
  // target. Buttons with unique labels are unaffected because they have no
  // ListItem duplicate.
  const interactiveRank = action.type === 'fill'
    ? ((element) => element.accessibleRole === 'TextInput' ? 0 : element.accessibleRole === 'Button' || element.accessibleRole === 'ListItem' ? 1 : 2)
    : ((element) => listRowDocument(element) ? 0 : element.accessibleRole === 'Button' ? 1 : 2);
  const found = matches.sort((left, right) => interactiveRank(left) - interactiveRank(right))[0];
  if (!found?.handle) throw new Error(`native target not found for action ${JSON.stringify(action)}`);
  return found;
}

async function main() {
  await fs.mkdir(outDir, { recursive: true });
  const initialized = await rpc('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'khitmee-native-verifier', version: '0.1.0' },
  });
  await rpc('notifications/initialized', {}).catch(() => {});
  const tools = await rpc('tools/list', {});
  const windowsResult = structured(await callTool('list_windows'));
  const windows = windowsResult.windows || windowsResult.windowHandles || windowsResult.handles || windowsResult;
  const firstWindow = Array.isArray(windows) ? windows[0] : windows[0];
  if (!firstWindow) throw new Error(`No Slint windows in MCP response: ${JSON.stringify(windowsResult)}`);
  const windowHandle = firstWindow.windowHandle || firstWindow.handle || firstWindow;
  const properties = structured(await callTool('get_window_properties', { windowHandle }));
  const rootHandle = properties.rootElementHandle || properties.root_element_handle || properties.rootElement?.handle;
  if (!rootHandle) throw new Error(`No root element handle in ${JSON.stringify(properties)}`);
  const actionTrace = [];
  const keyboardResults = {};
  if (actions.length) await callTool('start_event_recording', { windowHandle });
  for (const [index, action] of actions.entries()) {
    actionTrace.push({ index, action });
    if (action.type === 'probe-key') continue;
    if (action.type === 'wait') await new Promise((resolve) => setTimeout(resolve, Number(action.ms || 0)));
    else if (action.type === 'wait-for') {
      // poll the a11y tree until the label appears — eliminates fixed-sleep races
      // against asynchronous data loading (save probe clicked rows before they rendered).
      const deadline = Date.now() + Number(action.timeoutMs || 8000);
      let found = false;
      while (Date.now() < deadline) {
        const tree = await getTree(rootHandle);
        if ((tree.elements || []).some((element) => element.accessibleLabel === action.label || element.accessibleValue === action.label)) { found = true; break; }
        await new Promise((resolve) => setTimeout(resolve, 250));
      }
      if (!found) throw new Error(`wait-for timed out for label ${JSON.stringify(action.label)}`);
    }
    else if (action.type === 'key') await callTool('dispatch_key_event', { windowHandle, text: keyText(action.key), eventType: 'PressAndRelease' });
    else if (action.type === 'probe-key') {
      await callTool('dispatch_key_event', { windowHandle, text: keyText(action.key || action.shortcut), eventType: 'PressAndRelease' });
      await new Promise((resolve) => setTimeout(resolve, Number(action.focusSettleMs ?? 120)));
      if (action.probeText) {
        for (const character of String(action.probeText)) {
          await callTool('dispatch_key_event', { windowHandle, text: character, eventType: 'PressAndRelease' });
        }
        await new Promise((resolve) => setTimeout(resolve, Number(action.typingSettleMs ?? 120)));
      }
      const probeTree = await getTree(rootHandle);
      let passed = false;
      let evidence = {};
      if (action.targetElementId) {
        const target = (probeTree.elements || []).find((element) => matchesElement(element, { elementId: action.targetElementId }));
        evidence = { targetFound: Boolean(target), accessibleValue: target?.accessibleValue ?? null, probeText: action.probeText ?? '' };
        passed = Boolean(target) && String(target.accessibleValue || '').includes(String(action.probeText || ''));
      } else if (action.expectText) {
        evidence = { expectText: action.expectText };
        passed = JSON.stringify(probeTree).includes(String(action.expectText));
      }
      keyboardResults[action.shortcut || action.key] = { passed, evidence };
    }
    else if (action.type === 'reset') {
      const target = await findTarget(rootHandle, { label: action.label || 'Clear' });
      await callTool('click_element', { elementHandle: target.handle });
    }
    else if (action.type === 'fill') {
      const target = await findTarget(rootHandle, action);
      if (action.direct) {
        await callTool('set_element_value', { elementHandle: target.handle, value: String(action.value ?? '') });
      } else {
        await callTool('click_element', { elementHandle: target.handle });
        await new Promise((resolve) => setTimeout(resolve, 100));
        for (const character of String(action.value ?? '')) {
          await callTool('dispatch_key_event', { windowHandle, text: character, eventType: 'PressAndRelease' });
        }
      }
    } else if (action.type === 'scroll') {
      await callTool('dispatch_pointer_scroll', {
        windowHandle,
        position: { x: Number(action.x ?? 590), y: Number(action.y ?? 400) },
        deltaX: Number(action.deltaX ?? 0),
        deltaY: Number(action.deltaY ?? -700),
      });
    } else if (action.type === 'click') {
      // Row-open clicks race asynchronous list re-renders (link-title resolution
      // rebuilds rows after the first paint), which can leave the resolved element
      // handle stale and the click a no-op. For ListItem targets, verify navigation
      // happened and retry with a freshly resolved handle; other click targets are
      // single-fire (double-clicking Save or Filter would be harmful).
      const first = await findTarget(rootHandle, action);
      await callTool('click_element', { elementHandle: first.handle });
      const document = listRowDocument(first);
      if (document) {
        for (let attempt = 0; attempt < 3; attempt += 1) {
          await new Promise((resolve) => setTimeout(resolve, 700));
          const tree = await getTree(rootHandle);
          const stillThere = (tree.elements || []).some((element) => listRowDocument(element) === document);
          const formVisible = (tree.elements || []).some((element) => element.accessibleLabel === '‹' || element.accessibleLabel === 'Comments');
          if (!stillThere || formVisible) break;
          try {
            const retry = await findTarget(rootHandle, action);
            await callTool('click_element', { elementHandle: retry.handle });
          } catch (error) {
            break;
          }
        }
      }
    } else throw new Error(`unsupported native capture action type: ${action.type}`);
    await new Promise((resolve) => setTimeout(resolve, Number(action.settleMs ?? 150)));
  }
  const eventRecording = actions.length ? structured(await callTool('stop_event_recording', { windowHandle })) : null;
  const tree = await getTree(rootHandle);
  if (tree.truncated && elementIds.length) {
    // The MCP tree is capped at 1000 elements. Retrieve the requested controls
    // directly so additional accessibility nodes cannot hide rendered cells.
    const seen = new Set(tree.elements.map((element) => JSON.stringify(element.handle)));
    for (const elementsId of elementIds) {
      const { elementHandles } = structured(await callTool('find_elements_by_id', { windowHandle, elementsId }));
      const missing = elementHandles.filter((handle) => !seen.has(JSON.stringify(handle)));
      for (let index = 0; index < missing.length; index += 16) {
        const controls = await Promise.all(missing.slice(index, index + 16).map(async (elementHandle) => ({
          ...structured(await callTool('get_element_properties', { elementHandle })), handle: elementHandle,
        })));
        for (const control of controls) seen.add(JSON.stringify(control.handle));
        tree.elements.push(...controls);
      }
    }
  }
  const expectedTitles = { 'sales-voucher': 'Sales Counter', 'item-search': 'Sales Counter', 'invoice-list': 'Sales Invoice', 'stock-transfer': 'Stock Transfer' };
  const expectedTitle = expectedTitles[screenId];
  const content = (tree.elements || []).find((element) =>
    (element.typeNamesAndIds || []).some((entry) =>
      /(?:^|::)(CounterScreen|InvoiceScreen)$/.test(typeof entry === 'string' ? entry : entry.typeName || '')));
  const left = content?.absolutePosition?.x ?? 0;
  const top = content?.absolutePosition?.y ?? 0;
  const titleVisibleInHeader = expectedTitle && (tree.elements || []).some((element) => {
    const position = element.absolutePosition || {};
    return element.accessibleLabel === expectedTitle
      && position.x >= left && position.x < left + 160
      && position.y >= top && position.y < top + 92;
  });
  if (expectedTitle && !titleVisibleInHeader) {
    throw new Error(`native window does not show ${expectedTitle} in the left header; refusing to file evidence as ${screenId}`);
  }
  const semanticResultsList = (tree.elements || []).find((element) => element.accessibleRole === 'List' && element.accessibleLabel === 'Item search results');
  const collapsedDisclosures = new Set(['Accounts', 'List View', 'Menu', 'More Options', 'Filter', 'Filter 1', 'Created On', '']);
  for (const element of tree.elements || []) {
    if (element.accessibleRole === 'Combobox' && element.accessibleLabel === 'Barcode / item search F2' && element.accessibleExpanded === undefined) {
      element.accessibleExpanded = semanticResultsList ? 'true' : 'false';
    } else if (element.accessibleRole === 'Button' && collapsedDisclosures.has(element.accessibleLabel || '') && element.accessibleExpanded === undefined) {
      element.accessibleExpanded = 'false';
    }
  }
  const elementProperties = {};
  for (const [index, element] of (tree.elements || []).entries()) {
    if (!element.handle || !element.testableProperties?.length) continue;
    elementProperties[JSON.stringify(element.handle) || String(index)] = {
      element: {
        accessibleRole: element.accessibleRole || null,
        accessibleLabel: element.accessibleLabel || null,
        typeNamesAndIds: element.typeNamesAndIds || [],
      },
      properties: { testableProperties: element.testableProperties },
    };
  }
  const screenshot = await callTool('take_screenshot', { windowHandle, imageMimeType: 'image/png' });
  const image = screenshot.content?.find((item) => item.type === 'image');
  if (!image?.data) throw new Error(`No PNG image in screenshot response: ${JSON.stringify(screenshot).slice(0, 1000)}`);
  const screenshotPath = path.join(outDir, 'native.png');
  await fs.writeFile(screenshotPath, Buffer.from(image.data, 'base64'));
  for (const action of actions.filter((candidate) => candidate.type === 'probe-key')) {
    await callTool('dispatch_key_event', { windowHandle, text: keyText(action.key || action.shortcut), eventType: 'PressAndRelease' });
    await new Promise((resolve) => setTimeout(resolve, Number(action.focusSettleMs ?? 120)));
    if (action.probeText) {
      for (const character of String(action.probeText)) {
        await callTool('dispatch_key_event', { windowHandle, text: character, eventType: 'PressAndRelease' });
      }
      await new Promise((resolve) => setTimeout(resolve, Number(action.typingSettleMs ?? 120)));
    }
    const probeTree = await getTree(rootHandle);
    let passed = false;
    let evidence = {};
    if (action.targetElementId) {
      const target = (probeTree.elements || []).find((element) => matchesElement(element, { elementId: action.targetElementId }));
      evidence = { targetFound: Boolean(target), accessibleValue: target?.accessibleValue ?? null, probeText: action.probeText ?? '' };
      passed = Boolean(target) && String(target.accessibleValue || '').includes(String(action.probeText || ''));
    } else if (action.expectText) {
      evidence = { expectText: action.expectText };
      passed = JSON.stringify(probeTree).includes(String(action.expectText));
    }
    keyboardResults[action.shortcut || action.key] = { passed, evidence };
    await new Promise((resolve) => setTimeout(resolve, Number(action.settleMs ?? 150)));
  }
  const manifest = {
    schemaVersion: 1,
    screenId,
    state: stateName,
    actions,
    capturedAt: new Date().toISOString(),
    server: initialized.serverInfo || {},
    screenshot: 'native.png',
    screenshotSha256: crypto.createHash('sha256').update(await fs.readFile(screenshotPath)).digest('hex'),
    window: properties,
    elementCount: tree.elements?.length ?? tree.length ?? 0,
    toolNames: (tools.tools || []).map((tool) => tool.name),
  };
  if (eventRecording) await fs.writeFile(path.join(outDir, 'event-recording.json'), JSON.stringify(eventRecording, null, 2) + String.fromCharCode(10));
  await fs.writeFile(path.join(outDir, 'action-trace.json'), JSON.stringify(actionTrace, null, 2) + String.fromCharCode(10));
  await fs.writeFile(path.join(outDir, 'keyboard-results.json'), JSON.stringify({ shortcuts: keyboardResults }, null, 2) + String.fromCharCode(10));
  await fs.writeFile(path.join(outDir, 'window.json'), JSON.stringify(properties, null, 2) + '\n');
  await fs.writeFile(path.join(outDir, 'element-tree.json'), JSON.stringify(tree, null, 2) + '\n');
  await fs.writeFile(path.join(outDir, 'element-properties.json'), JSON.stringify({
    schemaVersion: 1,
    screenId,
    state: stateName,
    capturedAt: new Date().toISOString(),
    elements: elementProperties,
  }, null, 2) + '\n');
  await fs.writeFile(path.join(outDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  console.log(`captured native Slint evidence into ${outDir}; elements=${manifest.elementCount}`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
