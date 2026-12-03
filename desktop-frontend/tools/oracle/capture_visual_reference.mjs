/* Capture static equivalence scenes in Edge at one physical pixel per CSS pixel. */
import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import { chromium } from './desk_session.mjs';

const cases = JSON.parse(await readFile(process.argv[2], 'utf8'));
const browser = await chromium.launch({ channel: 'msedge', headless: true });
try {
  const context = await browser.newContext({ deviceScaleFactor: 1 });
  const page = await context.newPage();
  for (const { html, png, width, height } of cases) {
    await page.setViewportSize({ width, height });
    await page.goto(pathToFileURL(html).href);
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: png, animations: 'disabled' });
  }
  console.log(browser.version());
} finally {
  await browser.close();
}
