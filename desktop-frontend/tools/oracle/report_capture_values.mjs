import { setTimeout as delay } from 'node:timers/promises';
import { connectSlint } from './slint_session.mjs';

const slint = await connectSlint(Number(process.argv[2]));
const hasId = (item, id) => item.typeNamesAndIds?.some((entry) => entry.id === 'FrappeReportPanel::' + id);
const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();

async function captureGrid() {
  const [grid, body, frozen] = await Promise.all([
    slint.elementsById('FrappeReportPanel::grid-scroll', { shallow: true }),
    slint.elementsById('FrappeReportPanel::row-block'),
    slint.elementsById('FrappeReportPanel::frozen-rows'),
  ]);
  const area = grid.find((item) => hasId(item, 'grid-scroll'));
  if (!area?.size.height) throw new Error('native report grid has no scrollable body');
  const { x, y } = area.absolutePosition;
  const bottom = y + area.size.height;
  const right = x + area.size.width;
  const cells = [...body, ...frozen].flatMap((item) => {
    const match = /^Row (\d+), Column (\d+)$/.exec(item.accessibleDescription);
    const point = item.absolutePosition;
    if (!match || item.computedOpacity === 0 || !item.size?.width ||
      point.y + item.size.height <= y || point.y >= bottom ||
      point.x + item.size.width <= x || point.x >= right) return [];
    return [{ row: Number(match[1]), column: Number(match[2]), value: clean(item.accessibleLabel) }];
  });
  return { cells, x, y, bottom, right };
}

const rows = new Map();
function add(cells) {
  for (const cell of cells) {
    const columns = rows.get(cell.row) || new Map();
    if (columns.has(cell.column) && columns.get(cell.column) !== cell.value) {
      throw new Error('native report cell changed while scrolling');
    }
    columns.set(cell.column, cell.value);
    rows.set(cell.row, columns);
  }
}

let before = 0;
for (let step = 0; step < 100; step += 1) {
  let viewport = await captureGrid();
  add(viewport.cells);
  const position = { x: Math.floor((viewport.x + viewport.right) / 2), y: Math.floor((viewport.y + viewport.bottom) / 2) };
  const stride = Math.floor((viewport.right - viewport.x) * 0.7);
  let rightmost = 0;
  for (let horizontal = 0; horizontal < 15; horizontal += 1) {
    const right = Math.max(0, ...viewport.cells.map((cell) => cell.column));
    if (right <= rightmost) break;
    rightmost = right;
    await slint.scroll(position, 0, -stride);
    await delay(85);
    viewport = await captureGrid();
    add(viewport.cells);
  }
  await slint.scroll(position, 0, 20000);
  if (rows.size === before) break;
  before = rows.size;
  await slint.scroll(position, -Math.floor((viewport.bottom - viewport.y) * 0.72));
  await delay(100);
}
const columnCount = Math.max(0, ...[...rows.values()].map((columns) => Math.max(0, ...columns.keys())));
const count = Math.max(0, ...rows.keys());
if (!count || !columnCount || rows.size !== count) throw new Error('native report viewport omitted rows');
const result = [];
for (let index = 1; index <= count; index += 1) {
  const row = rows.get(index);
  if (row.size !== columnCount || !Array.from({ length: columnCount }, (_, column) => row.has(column + 1)).every(Boolean)) {
    throw new Error('native report viewport omitted cells in row ' + index);
  }
  result.push(JSON.stringify(Array.from({ length: columnCount }, (_, column) => row.get(column + 1))));
}
process.stdout.write(JSON.stringify(result));
