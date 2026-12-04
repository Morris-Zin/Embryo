import { connectSlint, eventually, listRowDocument } from './slint_session.mjs';

import { nativeObservation, openNativeHome } from './navigation.mjs';

const [port, route, width, height] = process.argv.slice(2);
const slint = await connectSlint(Number(port), { timeout: route.startsWith('/app/query-report/') ? 50000 : 18000 });
if (slint.properties.size.width !== Number(width) || slint.properties.size.height !== Number(height)) {
  throw new Error('native client did not reach the requested viewport');
}
const url = new URL(route, 'http://localhost');
const parts = url.pathname.split('/').slice(2).map(decodeURIComponent);
const reportFields = ['Company', 'From Date', 'To Date'];
const reportField = (label) => (element) => element.accessibleRole === 'TextInput' && element.accessibleLabel === label;
if (parts[0] === 'home' || !parts.length) await openNativeHome(slint);

await eventually(async () => {
  const elements = await slint.elements();
  const labels = elements.map((element) => element.accessibleLabel);
  if (parts[0] === 'khitmee-stock-transfer') {
    return labels.includes('Stock Transfer') && elements.some((element) =>
      element.accessibleLabel === 'Source warehouse' && element.accessibleRole === 'Combobox' && element.accessibleValue);
  }
  if (parts[0] === 'home' || !parts.length) {
    return true; // openNativeHome verified the workspace title and its readiness.
  }
  if (parts[0] === 'query-report') {
    // Startup ran with the pinned filters. The gateway also checks the
    // submitted values and populated synchronous response before capture.
    const heading = elements.some((element) => element.accessibleLabel === parts[1] &&
      element.typeNamesAndIds?.some(({ id }) => id === 'FrappeReportPanel::report-heading'));
    const exportReady = elements.some((element) => element.accessibleRole === 'Button' &&
      element.accessibleLabel === 'Export CSV' && element.accessibleEnabled);
    return heading && exportReady && reportFields.every((label) => elements.some(reportField(label)));
  }
  if (parts[1] === 'view' && parts[2] === 'tree') return labels.includes('Show all including disabled');
  if (parts[1]) {
    // The form exposes the loaded invoice identity directly. The workspace
    // breadcrumb can move when shell chrome changes, independently of loading.
    const crumb = elements.find((element) => element.accessibleLabel === 'Back to list');
    const doctype = crumb?.accessibleValue;
    return doctype?.toLowerCase().replaceAll(' ', '-') === parts[0] && elements.some((element) =>
      element.accessibleRole === 'Text' && (parts[1] === 'new'
        ? element.accessibleLabel === `New ${doctype}`
        : element.accessibleValue === parts[1]) &&
      element.typeNamesAndIds?.some(({ id }) => id === 'FrappeFormView::document-title'));
  }
  const observation = await nativeObservation(slint).catch(() => null);
  return observation?.route === '/app/sales-invoice' && elements.some(listRowDocument);
}, 'native requested Desk data', parts[0] === 'query-report' ? 65000 : 12000);
