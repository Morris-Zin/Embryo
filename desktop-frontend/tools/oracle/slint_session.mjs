import { setTimeout as delay } from 'node:timers/promises';

export function listRowDocument(element) {
  const name = element.testableProperties?.find(({ name }) => name === 'test-document-name')?.value;
  return name || (element.accessibleRole === 'ListItem' && element.accessibleLabel) || '';
}

export async function eventually(read, description, timeoutMs = 10000) {
  const deadline = performance.now() + timeoutMs;
  do {
    const value = await read();
    if (value) return value;
    await delay(25);
  } while (performance.now() < deadline);
  throw new Error(`timed out waiting for ${description}`);
}

export async function connectSlint(port, { minimumWidth = 0, timeout = 18000 } = {}) {
  let nextId = 1;
  async function rpc(method, params) {
    const response = await fetch(`http://127.0.0.1:${port}/mcp`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream' },
      body: JSON.stringify({ jsonrpc: '2.0', id: nextId++, method, params }),
      signal: AbortSignal.timeout(4000),
    });
    if (!response.ok) throw new Error(`Slint MCP ${method} returned HTTP ${response.status}`);
    const body = await response.text();
    const data = response.headers.get('content-type')?.includes('text/event-stream')
      ? body.split('\n').filter((line) => line.startsWith('data:')).map((line) => line.slice(5)).join('\n') : body;
    const payload = JSON.parse(data);
    if (payload.error) throw new Error(`Slint MCP rejected ${method}`);
    return payload.result;
  }
  async function call(name, args = {}) {
    const result = await rpc('tools/call', { name, arguments: args });
    if (result.isError) throw new Error(`Slint MCP could not ${name}`);
    return result;
  }
  async function structured(name, args) {
    const result = await call(name, args);
    return result.structuredContent || JSON.parse(result.content.find((item) => item.type === 'text').text);
  }
  const { windowHandle, properties } = await eventually(async () => {
    try {
      for (const windowHandle of (await structured('list_windows')).windowHandles) {
        const properties = await structured('get_window_properties', { windowHandle });
        if ((properties.size?.width ?? 0) >= minimumWidth) return { windowHandle, properties };
      }
    } catch { return null; }
    return null;
  }, 'native MCP window', timeout);
  const root = properties.rootElementHandle;
  if (!root) throw new Error('native oracle window has no root element');
  return {
    properties,
    async find(label, role) {
      const queryStack = [{ matchDescendants: true }, { matchElementAccessibleLabel: label }];
      if (role) queryStack.push({ matchElementAccessibleRole: role });
      const { elementHandles = [] } = await structured('query_element_descendants', {
        elementHandle: root, queryStack,
      });
      const [handle] = elementHandles;
      return handle ? { handle } : null;
    },
    elementProperties: (element) => structured('get_element_properties', { elementHandle: element.handle }),
    async elementsById(id, { shallow = false } = {}) {
      const { elementHandles } = await structured('find_elements_by_id', { windowHandle, elementsId: id });
      const results = await Promise.all(elementHandles.map((elementHandle) =>
        structured('get_element_tree', { elementHandle, maxElements: shallow ? 1 : 1000 })));
      if (!shallow && results.some((result) => result.truncated)) throw new Error('native oracle subtree was truncated');
      return results.flatMap((result) => result.elements);
    },
    async elements({ complete = false } = {}) {
      const result = await structured('get_element_tree', { elementHandle: root, maxElements: 1000 });
      if (!Array.isArray(result.elements)) throw new Error('native oracle did not return an element tree');
      if (result.truncated) {
        const { elementHandles } = await structured('find_elements_by_id', {
          windowHandle, elementsId: 'AppWindow::shell-chrome',
        });
        const seen = new Set(result.elements.map((element) => JSON.stringify(element.handle)));
        for (const handle of elementHandles) {
          const shell = await structured('get_element_tree', { elementHandle: handle, maxElements: 1000 });
          result.elements.push(...shell.elements.filter((element) => !seen.has(JSON.stringify(element.handle))));
        }
        if (complete) {
          const { elementHandles: descendants } = await structured('query_element_descendants', {
            elementHandle: root, queryStack: [], findAll: true,
          });
          const byHandle = new Map(result.elements.map((element) => [JSON.stringify(element.handle), element]));
          const elements = [result.elements[0]];
          for (const handle of descendants) {
            const known = byHandle.get(JSON.stringify(handle));
            if (known) elements.push(known);
            else elements.push({ ...await structured('get_element_properties', { elementHandle: handle }), handle });
          }
          return elements;
        }
      }
      return result.elements;
    },
    click: (element) => call('click_element', { elementHandle: element.handle }),
    activate: (element) => call('invoke_accessibility_action', { elementHandle: element.handle, action: 'Default_' }),
    scroll: (position, deltaY, deltaX = 0) => call('dispatch_pointer_scroll', { windowHandle, position, deltaY, deltaX }),
    key: (text, eventType = 'PressAndRelease') => call('dispatch_key_event', { windowHandle, text, eventType }),
    async screenshot() {
      const result = await call('take_screenshot', { windowHandle, imageMimeType: 'image/png' });
      const encoded = result.content.find((item) => item.type === 'image')?.data;
      if (!encoded) throw new Error('native oracle produced no screenshot');
      return Buffer.from(encoded, 'base64');
    },
  };
}

export function requireElement(elements, description, predicate) {
  const match = elements.find((element) => element.handle && predicate(element));
  if (!match) throw new Error(`native oracle could not find ${description}`);
  return match;
}
