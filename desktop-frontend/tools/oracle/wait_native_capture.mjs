import { connectSlint, eventually, requireElement } from './slint_session.mjs';

import { nativeAction, nativeObservation, openNativeHome } from './navigation.mjs';

const [port, route, width, height] = process.argv.slice(2);
const slint = await connectSlint(Number(port), { timeout: route.startsWith('/app/query-report/') ? 50000 : 18000 });
if (slint.properties.size.width !== Number(width) || slint.properties.size.height !== Number(height)) {
  throw new Error('native client did not reach the requested viewport');
}
const url = new URL(route, 'http://localhost');
const parts = url.pathname.split('/').slice(2).map(decodeURIComponent);
const reportFields = [['Company', 'company'], ['From Date', 'from_date'], ['To Date', 'to_date']];
const reportField = (label) => (element) => element.accessibleRole === 'TextInput' && element.accessibleLabel === label;
if (parts[0] === 'home' || !parts.length) await openNativeHome(slint);

if (parts[0] === 'sales-invoice' && parts[1] && parts[1] !== 'view' && parts[1] !== 'new') {
  await eventually(async () => (await slint.elements()).some((element) =>
    element.accessibleRole === 'ListItem' && element.accessibleLabel === parts[1]), 'calibrated invoice row', 15000);
  await nativeAction(slint, { op: 'row', document: parts[1] });
}

await eventually(async () => {
  const elements = await slint.elements();
  const labels = elements.map((element) => element.accessibleLabel);
  if (parts[0] === 'home' || !parts.length) {
    return true; // openNativeHome verified the workspace title and its readiness.
  }
  if (parts[0] === 'query-report') return reportFields.every(([label]) => elements.some(reportField(label)));
  if (parts[1] === 'view' && parts[2] === 'tree') return labels.includes('Show all including disabled');
  if (parts[1]) {
    // The form exposes the loaded invoice identity directly. The workspace
    // breadcrumb can move when shell chrome changes, independently of loading.
    return labels.includes('Back to list') && elements.some((element) =>
      element.accessibleRole === 'Text' && element.accessibleValue === parts[1] &&
      element.typeNamesAndIds?.some(({ id }) => id === 'FrappeFormView::document-title'));
  }
  const observation = await nativeObservation(slint).catch(() => null);
  return observation?.route === '/app/sales-invoice' && elements.some((element) =>
    element.accessibleRole === 'ListItem' && element.accessibleLabel?.trim());
}, 'native requested Desk data', 12000);

if (parts[0] === 'query-report') {
  for (const [label, field] of reportFields) {
    const value = url.searchParams.get(field);
    if (!value) throw new Error(`General Ledger filter ${field} is missing`);
    await slint.click(requireElement(await slint.elements(), label, reportField(label)));
    await slint.key('\x11', 'Press');
    try { await slint.key('a'); } finally { await slint.key('\x11', 'Release'); }
    await slint.key(value);
  }
  const run = await eventually(async () => (await slint.elements()).find((element) =>
    element.accessibleRole === 'Button' && element.accessibleLabel === 'Run'), 'General Ledger Run button');
  await slint.click(run);
  await eventually(async () => (await slint.elements()).some((element) =>
    element.accessibleRole === 'Button' && element.accessibleLabel === 'Export CSV' &&
    element.accessibleEnabled), 'General Ledger populated result', 60000);
}
