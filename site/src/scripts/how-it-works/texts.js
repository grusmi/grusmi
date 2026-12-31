const PREFIX = 'how.';
const FLAT = 'values';

export const PAIRS = ['process', 'core', 'context', 'scheduler', 'cache', 'log', 'permissions', 'driver'];

export const textsFrom = (catalog) => {
  const texts = {};
  for (const [key, text] of Object.entries(catalog)) {
    if (!key.startsWith(PREFIX)) continue;
    const path = key.slice(PREFIX.length).split('.');
    const flat = path.indexOf(FLAT);
    const parts = flat < 0 ? path : [...path.slice(0, flat + 1), path.slice(flat + 1).join('.')];
    const last = parts.pop();
    const holder = parts.reduce((node, part) => (node[part] ??= {}), texts);
    holder[last] = text;
  }
  return texts;
};

export const filled = (text, values) => text.replace(/\{\{(\w+)\}\}/g, (hole, name) => values[name] ?? hole);

export const written = (texts, side, value) => {
  if (value === null || value === undefined) return '';
  const text = String(value);
  if (!text.startsWith('@')) return text;
  const [key, ...rest] = text.slice(1).split(' ');
  if (key === 'cached') return filled(texts.sides.agents.cached, { read: rest[0], total: rest[1] });
  if (key.startsWith('register.')) return [texts.registers[key.slice(9)], written(texts, side, rest.join(' '))].join(' ');
  if (key.startsWith('name.')) return [texts.sides.os.names[key.slice(5)], ...rest].join(' ');
  return texts.sides[side].values[key];
};
