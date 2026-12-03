import { connectSlint, eventually } from './slint_session.mjs';

import { nativeObservation, openNativeHome } from './navigation.mjs';

const [port, route, width, height] = process.argv.slice(2);
const slint = await connectSlint(Number(port), { timeout: route.startsWith('/app/query-report/') ? 50000 : 18000 });
if (slint.properties.size.width !== Number(width) || slint.properties.size.height !== Number(height)) {
  throw new Error('native client did not reach the requested viewport');
}
const url = new URL(route, 'http://localhost');
const parts = url.pathname.split('/').slice(2).map(decodeURIComponent);
if (parts[0] === 'home' || !parts.length) await openNativeHome(slint);

await eventually(async () => {
  const elements = await slint.elements();
  const labels = elements.map((element) => element.accessibleLabel);
  if (parts[0] === 'home' || !parts.length) {
    return true; // openNativeHome verified the workspace title and its readiness.
  }
  if (parts[0] === 'query-report') return elements.some((element) =>
    element.accessibleLabel === 'Export CSV' && element.accessibleEnabled);
  if (parts[1] === 'view' && parts[2] === 'tree') return labels.includes('Show all including disabled');
  if (parts[1]) {
    return elements.some((element) => element.accessibleValue === parts[1] &&
      element.typeNamesAndIds?.some(({ id }) => id === 'FrappeFormView::document-title'));
  }
  const observation = await nativeObservation(slint).catch(() => null);
  return observation?.route === '/app/sales-invoice' && elements.some((element) =>
    element.accessibleRole === 'ListItem' && element.accessibleLabel?.trim());
}, 'native requested Desk data', parts[0] === 'query-report' ? 60000 : 12000);
