import fs from 'node:fs/promises';
import path from 'node:path';

// Reuse the existing extractor's pure DOM callback. Its CLI owns login,
// actions and traces, so executing the whole CLI here would create a second
// authentication flow and include data that a visual spec does not need.
const reference = await fs.readFile(new URL('../../tools/capture_reference.mjs', import.meta.url), 'utf8');
const callback = reference.match(/const dom = await page\.evaluate\((\(\) => \{[\s\S]*?\n    \})\);/u)?.[1];
if (!callback) throw new Error('capture_reference.mjs DOM extractor changed');

export async function captureTokens(page, evidence, theme) {
  const { designTokens: tokens } = await page.evaluate('(' + callback + ')()');
  // Resolve active inherited custom properties on this theme rather than
  // treating the last stylesheet declaration as the effective theme.
  tokens.cssVariables = await page.evaluate((names) => {
    const style = getComputedStyle(document.body);
    return Object.fromEntries(names.map((name) => [name, style.getPropertyValue(name).trim()])
      .filter(([, value]) => value));
  }, Object.keys(tokens.cssVariables));
  await fs.writeFile(path.join(evidence, theme + '-tokens.json'), JSON.stringify({
    route: '/app/home', state: theme, tokens,
  }));
}

export const inputSelector = [
  'input:not([type=hidden]):not(.ace_text-input)', 'textarea:not(.ace_text-input)', 'select', '[contenteditable=true]',
  '.ace_editor', 'button', '.control-value .like-disabled-input', '.control-value',
].join(', ');

export async function sample(page, element, evidence, id, state, provenance, field) {
  await page.mouse.move(0, 0);
  await page.evaluate(() => document.activeElement?.blur?.());
  await element.scrollIntoViewIfNeeded();
  const fieldType = provenance?.fieldType;
  const targetSelector = fieldType === 'Text Editor' ? '.ql-editor, [contenteditable=true]' :
    fieldType === 'Code' ? '.ace_editor' : inputSelector;
  const target = field ? element.locator(targetSelector).filter({ visible: true }).first() : element;
  const hasTarget = Boolean(await target.count());
  if (state === 'hover') {
    await (hasTarget ? target : element).hover({ timeout: 2500, force: true });
    if (!(await element.evaluate((node) => node.matches(':hover')))) return null;
  }
  if (state === 'focus') {
    const descendants = element.locator('a[href], button, input, [tabindex="0"], .ace_text-input')
      .filter({ visible: true }).first();
    const focus = field && hasTarget && await target.evaluate((node) => node.matches('input, select, textarea, button, [contenteditable=true]'))
      ? target : await descendants.count() ? descendants : element;
    await focus.focus({ timeout: 2500 });
    if (!(await element.evaluate((node) => node.contains(document.activeElement)))) return null;
  }
  const observed = await element.evaluate((node, { inputSelector, field }) => {
    const visible = (child) => child.getClientRects().length && getComputedStyle(child).visibility !== 'hidden';
    const geometry = (rect) => ({ x: rect.x, y: rect.y, width: rect.width, height: rect.height });
    const box = (item) => {
      const rect = item.getBoundingClientRect();
      const parent = item.parentElement?.getBoundingClientRect() ?? rect;
      const style = getComputedStyle(item);
      const sides = (prefix, suffix = '') => ['Top', 'Right', 'Bottom', 'Left'].map((side) => style[prefix + side + suffix]);
      return {
        geometry: geometry({ x: rect.x - parent.x, y: rect.y - parent.y, width: rect.width, height: rect.height }),
        padding: sides('padding'), margin: sides('margin'), borderWidths: sides('border', 'Width'),
        borderColors: sides('border', 'Color'), borderStyles: sides('border', 'Style'),
        radii: ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'].map((corner) => style['border' + corner + 'Radius']),
        color: style.color, background: style.backgroundColor, fontFamily: style.fontFamily,
        fontSize: style.fontSize, fontWeight: style.fontWeight, lineHeight: style.lineHeight,
        letterSpacing: style.letterSpacing, textAlign: style.textAlign, boxShadow: style.boxShadow,
        opacity: style.opacity, outline: [style.outlineWidth, style.outlineStyle, style.outlineColor, style.outlineOffset],
      };
    };
    const rect = node.getBoundingClientRect();
    const input = field ? [...node.querySelectorAll(inputSelector)].find(visible) : null;
    const label = field ? [...node.querySelectorAll('.control-label, .section-head, .grid-heading, .label-area')].find(visible) : null;
    const offset = (item) => item ? {
      x: item.getBoundingClientRect().x - rect.x, y: item.getBoundingClientRect().y - rect.y,
    } : null;
    let ancestor = node.parentElement;
    const surface = [];
    while (ancestor) {
      surface.push(getComputedStyle(ancestor).backgroundColor);
      ancestor = ancestor.parentElement;
    }
    const icons = [...node.querySelectorAll('svg, img, .icon')].filter(visible).slice(0, 16);
    const text = (item) => (item?.innerText || '').trim().slice(0, 350);
    const help = [...node.querySelectorAll('.help-box, .help, small.text-muted')]
      .filter(visible).map(text).filter(Boolean).join('\n').slice(0, 350);
    const required = Boolean([...node.querySelectorAll('.reqd, .required')].find(visible));
    const checkbox = input?.type === 'checkbox' || Boolean(input?.matches?.('input[type=checkbox]'));
    return {
      kind: node.tagName.toLowerCase(),
      box: box(node), input: input ? box(input) : null, label: label ? box(label) : null,
      inputOffset: offset(input), labelOffset: offset(label),
      labelGap: input && label ? input.getBoundingClientRect().top - label.getBoundingClientRect().bottom : null,
      icons: icons.map((icon) => geometry({
        x: icon.getBoundingClientRect().x - rect.x, y: icon.getBoundingClientRect().y - rect.y,
        width: icon.getBoundingClientRect().width, height: icon.getBoundingClientRect().height,
      })),
      surface,
      preview: {
        text: input && !checkbox ? (input.selectedOptions?.[0]?.textContent ?? input.value ?? '') || text(input) : text(label) || text(node),
        label: text(label), placeholder: input?.placeholder ?? input?.getAttribute?.('data-placeholder') ?? '',
        checked: input?.checked ?? false,
        readOnly: Boolean(input?.matches(':disabled, [readonly], .control-value, .like-disabled-input')),
        help, required,
      },
    };
  }, { inputSelector: targetSelector, field });
  const rect = await element.boundingBox();
  if (!rect || rect.width < 1 || rect.height < 1) return null;
  const filename = id + '--' + state + '.png';
  await element.screenshot({ path: path.join(evidence, filename), animations: 'disabled', caret: 'hide', timeout: 4000 });
  return { ...observed, provenance, screenshot: filename };
}
