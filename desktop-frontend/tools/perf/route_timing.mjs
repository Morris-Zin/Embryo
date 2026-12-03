import fs from 'node:fs/promises';
import { eventually } from '../oracle/slint_session.mjs';

// The renderer supplies timestamps. Polling the file only transports them.
export async function readNativeTrace(tracePath) {
  const contents = await fs.readFile(tracePath, 'utf8').catch((error) => {
    if (error.code === 'ENOENT') return '';
    throw error;
  });
  return contents.split('\n').slice(0, -1).map((line) => JSON.parse(line));
}

export function nativeRouteTiming(tracePath) {
  let previous = 0;
  return {
    async arm() {
      previous = (await readNativeTrace(tracePath)).at(-1)?.id ?? 0;
    },
    async ready(route) {
      return eventually(async () => {
        const events = (await readNativeTrace(tracePath)).filter((entry) => entry.id > previous && entry.route === route);
        const start = events.find((entry) => entry.event === 'start');
        if (!start) return null;
        const frame = events.find((entry) => entry.id === start.id && entry.event === 'first_frame');
        const data = events.find((entry) => entry.id === start.id && entry.event === 'data_frame');
        if (!frame || !data) return null;
        return { paint: frame.ms - start.ms, data: data.ms - start.ms };
      }, `native rendered route ${route}`, 15000);
    },
  };
}

// Installed before Desk boot so hard navigation paint and long tasks are buffered.
export function installWebRouteTiming() {
  const entries = { paint: [], longtask: [] };
  for (const type of Object.keys(entries)) {
    if (!PerformanceObserver.supportedEntryTypes.includes(type)) continue;
    const observer = new PerformanceObserver((list) => entries[type].push(...list.getEntries()));
    observer.observe({ type, buffered: true });
  }
  let next = 0;
  window.khitmeeRouteTiming = {
    entries,
    arm(route) {
      const prefix = `khitmee-route-${++next}`;
      const before = location.href;
      const [, , , encodedDocument] = route.split('/');
      const expectedDocument = encodedDocument ? decodeURIComponent(encodedDocument) : null;
      let start;
      let paint;
      let dataPending = false;
      let navigation;
      let shellPending = false;
      let timer;
      function routeClicked(event) {
        start = performance.mark(`${prefix}-start`, { startTime: event.timeStamp }).startTime;
      }
      window.addEventListener('click', routeClicked, { capture: true, once: true });
      function routeCommitted() {
        if (location.href !== before && navigation === undefined) {
          navigation = performance.mark(`${prefix}-navigation`).startTime;
        }
      }
      window.navigation?.addEventListener('currententrychange', routeCommitted);
      function stop() {
        clearTimeout(timer);
        timer = null;
        window.removeEventListener('click', routeClicked, true);
        window.navigation?.removeEventListener('currententrychange', routeCommitted);
      }
      const result = new Promise((resolve, reject) => {
        // A requestAnimationFrame callback precedes paint. The next callback
        // marks the point by which the preceding visible DOM frame has painted.
        function frame() {
          if (!timer) return;
          if (paint === undefined && shellPending) {
            paint = performance.mark(`${prefix}-paint`).startTime;
          }
          const [kind, doctype, name] = window.frappe?.get_route?.() ?? [];
          const routed = location.href !== before && doctype === 'Sales Invoice' &&
            (expectedDocument ? kind === 'Form' && name === expectedDocument : kind === 'List');
          const visible = (selector) => [...document.querySelectorAll(selector)]
            .some((element) => element.getClientRects().length > 0);
          if (routed && navigation === undefined) {
            routeCommitted();
          }
          if (routed && visible(expectedDocument ? '.form-page' : '.list-view')) shellPending = true;
          if (dataPending) {
            stop();
            const end = performance.mark(`${prefix}-data-frame`).startTime;
            const started = start ?? navigation;
            resolve({
              paint: paint - started,
              data: end - started,
              long_tasks: entries.longtask.filter((entry) => entry.startTime >= started && entry.startTime < end).length,
            });
            return;
          }
          if (routed && (expectedDocument
            ? window.cur_frm?.doc?.name === expectedDocument && visible('.form-layout')
            : visible('.list-row a[data-doctype="Sales Invoice"]'))) {
            performance.mark(`${prefix}-data-applied`);
            dataPending = true;
            shellPending = true;
          }
          requestAnimationFrame(frame);
        }
        timer = setTimeout(() => {
          stop();
          reject(new Error(`Desk did not paint ${route}`));
        }, 15000);
        requestAnimationFrame(frame);
      });
      result.catch(() => {});
      this.result = result;
    },
  };
}

export function webRouteTiming(page) {
  return {
    arm: (route) => page.evaluate((value) => window.khitmeeRouteTiming.arm(value), route),
    ready: () => page.evaluate(() => window.khitmeeRouteTiming.result),
  };
}
