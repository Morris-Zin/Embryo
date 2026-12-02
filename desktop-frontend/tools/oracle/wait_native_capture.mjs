import { connectSlint, eventually } from './slint_session.mjs';

const [port, route, width, height] = process.argv.slice(2);
const slint = await connectSlint(Number(port));
if (slint.properties.size.width !== Number(width) || slint.properties.size.height !== Number(height)) {
  throw new Error('native client did not reach the requested viewport');
}
const parts = new URL(route, 'http://localhost').pathname.split('/').slice(2).map(decodeURIComponent);
await eventually(async () => {
  const elements = await slint.elements();
  const labels = elements.map((element) => element.accessibleLabel);
  if (parts[0] === 'home' || !parts.length) {
    return labels.includes('Refresh workspace') && labels.includes('Home') && !labels.includes('Guest');
  }
  if (parts[0] === 'query-report') return labels.includes(parts[1]) && labels.includes('Refresh');
  if (parts[1] === 'view' && parts[2] === 'tree') return labels.includes('Show all including disabled');
  if (parts[1]) return labels.includes('Back to list') && labels.some((label) => label?.includes(parts[1]));
  return labels.some((label) => label === 'Home / Sales Invoice') && elements.some((element) =>
    element.accessibleRole === 'ListItem' && element.accessibleLabel?.startsWith('ACC-SINV-'));
}, 'native requested Desk data', 12000);
