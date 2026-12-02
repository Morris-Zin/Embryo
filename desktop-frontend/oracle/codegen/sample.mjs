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
        display: style.display, position: style.position, overflowX: style.overflowX, overflowY: style.overflowY,
        zIndex: style.zIndex, whiteSpace: style.whiteSpace, textOverflow: style.textOverflow,
        textTransform: style.textTransform, verticalAlign: style.verticalAlign, objectFit: style.objectFit,
        width: style.width, height: style.height, minWidth: style.minWidth, minHeight: style.minHeight,
        maxWidth: style.maxWidth, maxHeight: style.maxHeight,
        flexDirection: style.flexDirection, flexWrap: style.flexWrap, justifyContent: style.justifyContent,
        alignItems: style.alignItems, alignContent: style.alignContent, rowGap: style.rowGap, columnGap: style.columnGap,
        flexGrow: style.flexGrow, flexShrink: style.flexShrink, flexBasis: style.flexBasis,
        alignSelf: style.alignSelf, order: style.order,
        gridTemplateColumns: style.gridTemplateColumns, gridTemplateRows: style.gridTemplateRows,
        gridColumn: style.gridColumn, gridRow: style.gridRow,
      };
    };
    const rootRect = node.getBoundingClientRect();
    const relative = (rect) => geometry({
      x: rect.x - rootRect.x, y: rect.y - rootRect.y, width: rect.width, height: rect.height,
    });
    const collapse = (value) => (value || '').replace(/\s+/g, ' ');
    const unionRect = (rects) => {
      const boxes = [...rects].filter((rect) => rect.width || rect.height);
      if (!boxes.length) return null;
      const left = Math.min(...boxes.map((rect) => rect.x));
      const top = Math.min(...boxes.map((rect) => rect.y));
      return geometry({
        x: left - rootRect.x, y: top - rootRect.y,
        width: Math.max(...boxes.map((rect) => rect.right)) - left,
        height: Math.max(...boxes.map((rect) => rect.bottom)) - top,
      });
    };
    const directText = (item) => {
      const pieces = [];
      const ranges = [];
      for (const child of item.childNodes) {
        if (child.nodeType !== Node.TEXT_NODE) continue;
        const value = collapse(child.textContent).trim();
        if (!value) continue;
        pieces.push(value);
        const range = document.createRange();
        range.selectNodeContents(child);
        ranges.push(...range.getClientRects());
        range.detach();
      }
      let text = pieces.join(' ');
      if (item instanceof HTMLInputElement || item instanceof HTMLTextAreaElement) {
        text = item.value || item.placeholder || item.getAttribute('data-placeholder') || text;
      } else if (item instanceof HTMLSelectElement) {
        text = item.selectedOptions?.[0]?.textContent?.trim() || text;
      }
      return { text: text.slice(0, 500), rect: unionRect(ranges) };
    };
    const serializeSvg = (item, style) => {
      if (!(item instanceof SVGElement)) return null;
      const clone = item.cloneNode(true);
      for (const use of [...clone.querySelectorAll('use')]) {
        const reference = use.getAttribute('href') || use.getAttribute('xlink:href');
        const target = reference?.startsWith('#') ? document.getElementById(reference.slice(1)) : null;
        if (!target) continue;
        const fragment = document.createDocumentFragment();
        for (const child of target.childNodes) fragment.appendChild(child.cloneNode(true));
        use.replaceWith(fragment);
      }
      clone.querySelectorAll('[id]').forEach((child) => child.removeAttribute('id'));
      clone.removeAttribute('id');
      clone.removeAttribute('class');
      if (!clone.getAttribute('viewBox')) {
        const rect = item.getBoundingClientRect();
        clone.setAttribute('viewBox', `0 0 ${Math.max(1, rect.width)} ${Math.max(1, rect.height)}`);
      }
      clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
      const serialized = clone.outerHTML;
      return {
        svg: serialized.replaceAll('currentColor', '#000000').slice(0, 20000),
        usesCurrentColor: serialized.includes('currentColor'),
      };
    };
    const structure = (() => {
      const limit = 180;
      const maximumDepth = 12;
      let count = 0;
      const build = (item, depth) => {
        if (count >= limit || depth > maximumDepth || !visible(item)) return null;
        if (item instanceof SVGElement && item.tagName.toLowerCase() !== 'svg') return null;
        const rect = item.getBoundingClientRect();
        count += 1;
        const style = getComputedStyle(item);
        const textual = directText(item);
        const className = typeof item.className === 'string' ? item.className : item.className?.baseVal || '';
        const result = {
          tag: item.tagName.toLowerCase(),
          className: collapse(className).trim().slice(0, 160),
          rect: relative(rect), box: box(item), text: textual.text, textRect: textual.rect,
          icon: null,
          children: [],
        };
        if (item instanceof SVGElement || item instanceof HTMLImageElement || className.split(/\s+/).includes('icon')) {
          const serialized = serializeSvg(item, style);
          result.icon = {
            svg: serialized?.svg || null,
            usesCurrentColor: Boolean(serialized?.usesCurrentColor),
            src: item instanceof HTMLImageElement ? item.currentSrc || item.src : '',
            alt: item instanceof HTMLImageElement ? item.alt || '' : item.getAttribute('aria-label') || '',
          };
        }
        if (!(item instanceof SVGElement)) {
          const childElements = [...item.children];
          if (item.shadowRoot) childElements.push(...item.shadowRoot.children);
          for (const child of childElements) {
            const built = build(child, depth + 1);
            if (built) result.children.push(built);
          }
        }
        return result;
      };
      return build(node, 0);
    })();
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
      structure,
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
