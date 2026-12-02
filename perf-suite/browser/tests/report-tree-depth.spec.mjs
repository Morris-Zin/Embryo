import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

const reportScript = fileURLToPath(new URL(
  "../../../apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.js",
  import.meta.url,
));

test("profit report rerenders the tree when the initial display is unproven", async ({ page }) => {
  await page.setContent('<div id="rows" style="width: 450px; height: 260px"></div>');
  await page.evaluate(() => {
    window.__ = (label) => label;
    window.frappe = {
      defaults: { get_user_default: () => "Company" },
      datetime: { get_today: () => "2026-11-27" },
      query_reports: {},
    };
    window.erpnext = {
      utils: { add_dimensions() {}, get_fiscal_year: () => ["2026", "2026-01-01", "2026-12-31"] },
    };
  });
  await page.addScriptTag({ path: reportScript });

  const depthCalls = await page.evaluate(() => {
    const { after_datatable_render: finalize } = frappe.query_reports["Fast Gross Profit"];
    const bodyScrollable = document.getElementById("rows");
    function observe({ isTree = true, focused = false, height = "260px", visible = [0, 1], child = {}, overrides = {} } = {}) {
      const calls = [];
      const rows = [
        { meta: { rowIndex: 0, indent: 0, isLeaf: false, isTreeNodeClose: false } },
        { meta: { rowIndex: 1, indent: 1, isLeaf: true, isTreeNodeClose: false, ...child } },
      ];
      finalize({
        options: { treeView: isTree },
        bodyScrollable,
        bodyRenderer: { hyperlist: { _config: { width: "450px", height } }, visibleRowIndices: visible },
        cellmanager: { $focusedCell: focused ? bodyScrollable : null },
        datamanager: { getRows: () => rows },
        rowmanager: { setTreeDepth: (depth) => calls.push(depth) },
        ...overrides,
      });
      return calls;
    }

    return {
      unchanged: observe(),
      collapsed: observe({ child: { isTreeNodeClose: true } }),
      deep: observe({ child: { indent: 4 } }),
      boundaryParent: observe({ child: { indent: 3, isLeaf: false } }),
      missingIndent: observe({ child: { indent: undefined } }),
      missingLeaf: observe({ child: { isLeaf: undefined } }),
      filtered: observe({ visible: [0] }),
      changedOrder: observe({ visible: [1, 0] }),
      changedViewport: observe({ height: "179px" }),
      focused: observe({ focused: true }),
      nonTree: observe({ isTree: false }),
      missingRenderer: observe({ overrides: { bodyRenderer: undefined } }),
      missingConfig: observe({ overrides: { bodyRenderer: { visibleRowIndices: [0, 1] } } }),
      missingScroller: observe({ overrides: { bodyScrollable: undefined } }),
      missingCellManager: observe({ overrides: { cellmanager: undefined } }),
      unknownRows: observe({ overrides: { datamanager: { getRows: () => ({ length: 2 }) } } }),
      unknownVisibleRows: observe({ visible: { length: 2 } }),
    };
  });
  expect(depthCalls).toEqual({
    unchanged: [],
    collapsed: [3],
    deep: [3],
    boundaryParent: [3],
    missingIndent: [3],
    missingLeaf: [3],
    filtered: [3],
    changedOrder: [3],
    changedViewport: [3],
    focused: [3],
    nonTree: [3],
    missingRenderer: [3],
    missingConfig: [3],
    missingScroller: [3],
    missingCellManager: [3],
    unknownRows: [3],
    unknownVisibleRows: [3],
  });
});
