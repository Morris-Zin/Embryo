#!/usr/bin/env node
/* Deterministic web reference capture for migration verification.
 * Captures screenshots, DOM control geometry, text, keyboard-relevant metadata and network/API traces.
 */
import { createRequire } from 'node:module';
import fs from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import { existsSync } from 'node:fs';

const require = createRequire(new URL('../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}

const baseUrl = arg('base-url', 'http://127.0.0.1:18087').replace(/\/$/, '');
const outDir = path.resolve(arg('out', 'desktop-frontend/evidence/web-reference'));
const routes = arg('routes', '/khitmee_sales,/khitmee_transfer').split(',').map((route) => route.trim()).filter(Boolean);
const username = arg('username', process.env.ERPNEXT_USERNAME || 'Administrator');
const password = arg('password', process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD || '');
const headless = arg('headed', 'false') !== 'true';
const stateName = arg('state', 'initial');
const actions = JSON.parse(arg('actions', '[]'));
if (!/^[a-z0-9][a-z0-9-]*$/.test(stateName)) throw new Error('state must be a lowercase evidence directory name');

async function sha256File(file) {
  return crypto.createHash('sha256').update(await fs.readFile(file)).digest('hex');
}

async function main() {
  await fs.mkdir(outDir, { recursive: true });
  const launchOptions = { headless };
  const devinChrome = 'C:/devin/chrome/chrome-win64/chrome.exe';
  if (process.platform === 'win32' && existsSync(devinChrome)) launchOptions.executablePath = devinChrome;
  else if (process.platform === 'win32') launchOptions.channel = 'chrome';
  const browser = await chromium.launch(launchOptions);
  const context = await browser.newContext({
    viewport: { width: 1180, height: 760 },
    deviceScaleFactor: 1,
    locale: 'en-US',
    timezoneId: 'UTC',
    reducedMotion: 'reduce',
    colorScheme: 'light',
  });
  const page = await context.newPage();
  const trace = [];
  const requests = [];
  page.on('console', (message) => trace.push({ type: 'console', level: message.type(), text: message.text() }));
  page.on('pageerror', (error) => trace.push({ type: 'pageerror', text: String(error) }));
  page.on('requestfinished', async (request) => {
    const response = await request.response();
    requests.push({
      url: request.url(),
      method: request.method(),
      resourceType: request.resourceType(),
      status: response?.status() ?? null,
      postData: request.postData()?.slice(0, 500) ?? null,
    });
  });
  page.on('requestfailed', (request) => {
    requests.push({ url: request.url(), method: request.method(), failure: request.failure()?.errorText ?? 'failed' });
  });

  if (password) {
    await page.goto(`${baseUrl}/login`, { waitUntil: 'domcontentloaded' });
    await page.fill('#login_email', username);
    await page.fill('#login_password', password);
    await Promise.all([
      page.waitForLoadState('networkidle').catch(() => {}),
      page.click('.btn-login, button[type="submit"]'),
    ]);
  }

  const manifest = {
    schemaVersion: 1,
    capturedAt: new Date().toISOString(),
    baseUrl,
    viewport: { width: 1180, height: 760, deviceScaleFactor: 1 },
    routes: [],
    authentication: password ? 'credentials supplied' : 'no credentials supplied',
  };

  for (const route of routes) {
    const id = route.replace(/^\//, '').replaceAll('/', '-').replaceAll('_', '-').replaceAll('#', '--') || 'root';
    const screenDir = stateName === 'initial' ? path.join(outDir, id) : path.join(outDir, id, stateName);
    await fs.mkdir(screenDir, { recursive: true });
    requests.length = 0;
    trace.length = 0;
    // Hash-only navigation would otherwise reuse the prior route's edited document.
    await page.goto('about:blank');
    const response = await page.goto(`${baseUrl}${route}`, { waitUntil: 'domcontentloaded' });
    await page.waitForLoadState('networkidle', { timeout: 15000 }).catch(() => {});
    await page.waitForTimeout(500);
    for (const [index, action] of actions.entries()) {
      const target = action.selector ? page.locator(action.selector).first() : null;
      trace.push({ type: 'capture-action', index, action });
      if (action.type === 'fill') await target.fill(String(action.value ?? ''));
      else if (action.type === 'click-if-exists') { if (await target.count() && await target.isVisible().catch(() => false)) await target.click(); }
      else if (action.type === 'click') await target.click();
      else if (action.type === 'press') await target.press(action.key);
      else if (action.type === 'key') await page.keyboard.press(action.key);
      else if (action.type === 'wait') await page.waitForTimeout(Number(action.ms || 0));
      else if (action.type === 'select') await target.selectOption(String(action.value ?? ''));
      else throw new Error(`unsupported capture action type: ${action.type}`);
      await page.waitForTimeout(Number(action.settleMs ?? 150));
    }
    await page.waitForTimeout(250);

    const screenshotPath = path.join(screenDir, 'reference.png');
    await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });

    const dom = await page.evaluate(() => {
      const frequency = (values) => {
        const counts = new Map();
        for (const value of values.filter(Boolean)) counts.set(value, (counts.get(value) || 0) + 1);
        return [...counts.entries()]
          .sort((left, right) => right[1] - left[1] || left[0].localeCompare(right[0]))
          .map(([value, count]) => ({ value, count }));
      };
      const cssVariables = {};
      for (const sheet of document.styleSheets) {
        let rules;
        try { rules = sheet.cssRules; } catch { continue; }
        for (const rule of rules) {
          if (!rule.style) continue;
          for (const property of rule.style) {
            if (!property.startsWith('--')) continue;
            cssVariables[property] = rule.style.getPropertyValue(property).trim();
          }
        }
      }
      const bodyStyle = getComputedStyle(document.body);
      const controls = [...document.querySelectorAll('input,select,button,textarea,a,[role]')].map((element) => {
        const rect = element.getBoundingClientRect();
        const style = getComputedStyle(element);
        return {
          tag: element.tagName.toLowerCase(),
          id: element.id || '',
          role: element.getAttribute('role') || '',
          text: (element.innerText || element.value || element.getAttribute('aria-label') || '').trim(),
          ariaLabel: element.getAttribute('aria-label') || '',
          accessibilityName: (() => {
            const explicit = element.getAttribute('aria-label');
            if (explicit) return explicit.trim();
            const labelledBy = element.getAttribute('aria-labelledby');
            if (labelledBy) return labelledBy.split(/\s+/).map((id) => document.getElementById(id)?.innerText || '').join(' ').trim();
            const label = element.closest('label');
            if (!label || label.control !== element) return '';
            const clone = label.cloneNode(true);
            const sourceSelects = [...label.querySelectorAll('select')];
            [...clone.querySelectorAll('select')].forEach((copy, index) => {
              const source = sourceSelects[index];
              if (source === element) copy.remove();
              else {
                const selected = source.options[source.selectedIndex >= 0 ? source.selectedIndex : 0];
                copy.replaceWith(document.createTextNode(selected ? selected.textContent : ''));
              }
            });
            const sourceInputs = [...label.querySelectorAll('input,textarea')];
            [...clone.querySelectorAll('input,textarea')].forEach((copy, index) => {
              if (sourceInputs[index] === element) copy.remove();
            });
            return (clone.innerText || '').trim();
          })(),
          hasAccessibilityName: Boolean(element.getAttribute('aria-label') || element.getAttribute('aria-labelledby') || (element.closest('label') && (element.closest('label').control === element || element.tagName === 'SELECT'))),
          ariaExpanded: element.getAttribute('aria-expanded') || '',
          keyboard: [...new Set([
            ...element.querySelectorAll('kbd'),
            ...(element.closest('label')?.querySelectorAll('kbd') || []),
          ].map((kbd) => kbd.textContent.trim()).filter(Boolean))],
          inputType: element.getAttribute('type') || '',
          placeholder: element.getAttribute('placeholder') || '',
          value: element.value || '',
          selectedText: element.tagName === 'SELECT' ? (element.selectedOptions[0]?.textContent || '').trim() : '',
          geometry: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
          visible: rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden' && style.display !== 'none',
          disabled: Boolean(element.disabled),
          focusOutline: style.outlineStyle,
          computedStyle: {
            color: style.color,
            backgroundColor: style.backgroundColor,
            fontFamily: style.fontFamily,
            fontSize: style.fontSize,
            fontWeight: style.fontWeight,
            lineHeight: style.lineHeight,
            letterSpacing: style.letterSpacing,
            borderColor: style.borderColor,
            borderWidth: style.borderWidth,
            borderRadius: style.borderRadius,
            boxShadow: style.boxShadow,
            padding: style.padding,
            margin: style.margin,
            opacity: style.opacity,
            outlineColor: style.outlineColor,
            outlineWidth: style.outlineWidth,
            outlineStyle: style.outlineStyle,
          },
        };
      });
      const visible = controls.filter((control) => control.visible);
      const designTokens = {
        cssVariables,
        body: {
          color: bodyStyle.color,
          backgroundColor: bodyStyle.backgroundColor,
          fontFamily: bodyStyle.fontFamily,
          fontSize: bodyStyle.fontSize,
          fontWeight: bodyStyle.fontWeight,
          lineHeight: bodyStyle.lineHeight,
        },
        typography: {
          fontFamilies: frequency(visible.map((control) => control.computedStyle.fontFamily)),
          fontSizes: frequency(visible.map((control) => control.computedStyle.fontSize)),
          fontWeights: frequency(visible.map((control) => control.computedStyle.fontWeight)),
          lineHeights: frequency(visible.map((control) => control.computedStyle.lineHeight)),
        },
        colors: {
          text: frequency(visible.map((control) => control.computedStyle.color)),
          backgrounds: frequency(visible.map((control) => control.computedStyle.backgroundColor)),
          borders: frequency(visible.map((control) => control.computedStyle.borderColor)),
          focus: frequency(visible.map((control) => control.computedStyle.outlineColor)),
        },
        spacing: {
          padding: frequency(visible.map((control) => control.computedStyle.padding)),
          margins: frequency(visible.map((control) => control.computedStyle.margin)),
          controlHeights: frequency(visible.map((control) => `${Math.round(control.geometry.height * 100) / 100}px`)),
        },
        borders: {
          widths: frequency(visible.map((control) => control.computedStyle.borderWidth)),
          radii: frequency(visible.map((control) => control.computedStyle.borderRadius)),
        },
        shadows: frequency(visible.map((control) => control.computedStyle.boxShadow).filter((value) => value && value !== 'none')),
      };
      return {
        title: document.title,
        h1: document.querySelector('h1')?.innerText?.trim() || '',
        bodyText: document.body.innerText,
        controls,
        pageShortcuts: [...document.querySelectorAll('kbd')].map((kbd) => kbd.textContent.trim()).filter(Boolean),
        designTokens,
      };
    });

    let ariaSnapshot = '';
    try {
      ariaSnapshot = await page.locator('body').ariaSnapshot();
    } catch (error) {
      ariaSnapshot = `aria snapshot unavailable: ${error}`;
    }

    await fs.writeFile(path.join(screenDir, 'dom.json'), JSON.stringify(dom, null, 2) + '\n');
    await fs.writeFile(path.join(screenDir, 'design-tokens.json'), JSON.stringify({
      schemaVersion: 1,
      source: 'computed-dom-and-css-variables',
      route,
      state: stateName,
      capturedAt: new Date().toISOString(),
      tokens: dom.designTokens,
    }, null, 2) + '\n');
    await fs.writeFile(path.join(screenDir, 'accessibility.txt'), ariaSnapshot + '\n');
    await fs.writeFile(path.join(screenDir, 'trace.json'), JSON.stringify({ events: trace, requests }, null, 2) + '\n');
    manifest.routes.push({
      route,
      id,
      httpStatus: response?.status() ?? null,
      screenshot: path.relative(outDir, screenshotPath).replaceAll('\\', '/'),
      screenshotSha256: await sha256File(screenshotPath),
      controls: dom.controls.length,
      title: dom.title,
      h1: dom.h1,
      state: stateName,
      actions,
    });
  }

  const manifestPath = path.join(outDir, 'manifest.json');
  const priorManifest = JSON.parse(await fs.readFile(manifestPath, 'utf8').catch(() => '{"routes":[]}'));
  const merged = new Map();
  for (const entry of priorManifest.routes || []) {
    if (entry?.id) merged.set(`${entry.state || 'initial'}:${entry.id}`, entry);
  }
  for (const entry of manifest.routes) merged.set(`${entry.state || 'initial'}:${entry.id}`, entry);
  manifest.routes = [...merged.values()];
  await fs.writeFile(manifestPath, JSON.stringify(manifest, null, 2) + '\n');
  await browser.close();
  console.log(`captured ${manifest.routes.length} reference routes into ${outDir}`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
