import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const css = readFileSync(resolve('src/styles/tokens.css'), 'utf8');

function colorsIn(selector) {
  const block = css.match(new RegExp(`${selector}[^{]*\\{([^}]+)\\}`))[1];
  return Object.fromEntries([...block.matchAll(/--([\w-]+): (#[0-9a-f]{6});/g)].map(([, name, value]) => [name, value]));
}

export const themes = { light: colorsIn(":root\\[data-theme='light'\\]"), dark: colorsIn(":root\\[data-theme='dark'\\]") };
export const scene = colorsIn('\\.scene-colors');

function luminance(color) {
  const [red, green, blue] = [1, 3, 5].map((start) => {
    const channel = Number.parseInt(color.slice(start, start + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

export function contrast(one, other) {
  const [darker, lighter] = [luminance(one), luminance(other)].sort((a, b) => a - b);
  return (lighter + 0.05) / (darker + 0.05);
}

const TEXT = 4.5;
const SHAPE = 3;

export const pairs = [
  ['ink', 'paper', TEXT],
  ['ink', 'surface', TEXT],
  ['ink', 'accent-surface', TEXT],
  ['ink-soft', 'paper', TEXT],
  ['ink-soft', 'surface', TEXT],
  ['accent', 'paper', TEXT],
  ['accent', 'surface', TEXT],
  ['accent', 'accent-surface', TEXT],
  ['paper', 'accent', TEXT],
  ['state-done', 'paper', TEXT],
  ['state-done', 'surface', TEXT],
  ['state-done', 'state-done-surface', TEXT],
  ['ink', 'state-done-surface', TEXT],
  ['state-waiting', 'paper', TEXT],
  ['state-waiting', 'surface', TEXT],
  ['state-waiting', 'state-waiting-surface', TEXT],
  ['ink', 'state-waiting-surface', TEXT],
  ['state-stopped', 'paper', TEXT],
  ['state-stopped', 'surface', TEXT],
  ['state-stopped', 'state-stopped-surface', TEXT],
  ['ink', 'state-stopped-surface', TEXT],
  ['code-keyword', 'surface', TEXT],
  ['code-variable', 'surface', TEXT],
  ['code-string', 'surface', TEXT],
  ['code-quiet', 'surface', TEXT],
  ['rule-strong', 'paper', SHAPE],
  ['rule-strong', 'surface', SHAPE],
  ['stone', 'paper', SHAPE],
  ['stone', 'surface', SHAPE],
  ['ink-away', 'paper', TEXT],
  ['process-a', 'paper', TEXT],
  ['process-b', 'paper', TEXT],
  ['process-a-start', 'paper', SHAPE],
  ['process-a-end', 'paper', SHAPE],
  ['process-b-start', 'paper', SHAPE],
  ['process-b-end', 'paper', SHAPE],
];

export const scenePairs = [
  ['foam', 'night-deep', TEXT],
  ['foam', 'night-high', TEXT],
  ['foam', 'dusk', TEXT],
  ['foam', 'night-ink', TEXT],
  ['mist', 'night-deep', TEXT],
  ['night-ink', 'red', TEXT],
  ['night-ink', 'foam', TEXT],
  ['night-ink', 'shallow', TEXT],
  ['night-ink', 'pass', TEXT],
  ['night-ink', 'dawn', TEXT],
  ['night-ink', 'day', TEXT],
  ['day-soft', 'day', TEXT],
  ['night-ink', 'morning', TEXT],
  ['foam', 'moon', SHAPE],
  ['slate', 'sun', SHAPE],
  ['slate', 'morning', SHAPE],
  ['slate', 'foam', SHAPE],
  ['slate', 'dawn', SHAPE],
  ['red', 'night-hill', SHAPE],
];

export function codeTheme(type) {
  const color = themes[type];
  const rule = (scope, foreground, fontStyle) => ({ scope, settings: { foreground, ...(fontStyle && { fontStyle }) } });
  return {
    name: `site-${type}`,
    type,
    colors: { 'editor.background': color.surface, 'editor.foreground': color.ink },
    tokenColors: [
      rule(['comment', 'punctuation.definition.comment'], color['code-quiet']),
      rule(['keyword', 'storage', 'entity.name.section', 'support.type.property-name', 'entity.name.tag'], color['code-keyword'], 'bold'),
      rule(['variable', 'constant'], color['code-variable']),
      rule(['string'], color['code-string']),
    ],
  };
}
