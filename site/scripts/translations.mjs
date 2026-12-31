import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const at = (...parts) => resolve(root, ...parts);
const json = (path) => JSON.parse(readFileSync(path, 'utf8'));
const digest = (text) => createHash('sha256').update(text).digest('hex').slice(0, 12);
const PLURAL = /_(zero|one|two|few|many|other)$/;
const SIGNED = /^source: .*\n/m;
const HOLES = /\{\{\w+\}\}|\[[A-Z_]+\]/g;

const languages = json(at('src/i18n/languages.json')).map(({ code }) => code);
const [source, ...translations] = languages;
const catalog = (code) => json(at('src/content/i18n', `${code}.json`));
const signatures = (code) => at('src/i18n/sources', `${code}.json`);
const pagesOf = (code) =>
  existsSync(at('src/content/docs', code.toLowerCase()))
    ? readdirSync(at('src/content/docs', code.toLowerCase()), { recursive: true }).filter((name) => name.endsWith('.mdx')).sort()
    : [];
const page = (code, name) => at('src/content/docs', code.toLowerCase(), name);
const original = (name) => digest(readFileSync(page(source, name), 'utf8'));
const holes = (text) => [...new Set(text.match(HOLES) ?? [])].sort().join(' ');

function pageProblems(code) {
  const english = pagesOf(source);
  const translated = pagesOf(code);
  const missing = english.filter((name) => !translated.includes(name));
  const extra = translated.filter((name) => !english.includes(name));
  const outdated = translated.filter(
    (name) => english.includes(name) && !readFileSync(page(code, name), 'utf8').includes(`\nsource: '${original(name)}'\n`),
  );
  return [
    ...missing.map((name) => ({ kind: 'missing', text: `${code}: the page ${name} is not translated` })),
    ...extra.map((name) => ({ kind: 'extra', text: `${code}: the page ${name} is not in ${source}` })),
    ...outdated.map((name) => ({ kind: 'outdated', text: `${code}: the page ${name} is out of date` })),
  ];
}

function catalogProblems(code) {
  const english = catalog(source);
  const translated = catalog(code);
  const signed = existsSync(signatures(code)) ? json(signatures(code)) : {};
  const isPlural = (key) => PLURAL.test(key) && english[key.replace(PLURAL, '_other')] !== undefined;
  const problems = [];
  for (const [key, text] of Object.entries(english)) {
    if (!translated[key]) problems.push({ kind: 'missing', text: `${code}: the key ${key} is missing` });
    else if (signed[key] !== digest(text)) problems.push({ kind: 'outdated', text: `${code}: the key ${key} is out of date` });
    else if (holes(text) !== holes(translated[key])) problems.push({ kind: 'extra', text: `${code}: the key ${key} does not keep ${holes(text)}` });
  }
  for (const key of Object.keys(translated)) {
    if (english[key] === undefined && !isPlural(key)) problems.push({ kind: 'extra', text: `${code}: the key ${key} is not used` });
  }
  return problems;
}

export const translationProblems = () => translations.flatMap((code) => [...pageProblems(code), ...catalogProblems(code)]);

function sign(code, names) {
  if (!translations.includes(code)) throw new Error(`${code} is not a translation in languages.json`);
  const pages = pagesOf(code).filter((name) => names.length === 0 || names.includes(name));
  for (const name of pages) {
    const text = readFileSync(page(code, name), 'utf8').replace(SIGNED, '');
    writeFileSync(page(code, name), text.replace(/^---\n/, `---\nsource: '${original(name)}'\n`));
  }
  if (names.length === 0) {
    mkdirSync(at('src/i18n/sources'), { recursive: true });
    const translated = catalog(code);
    const signed = Object.entries(catalog(source)).filter(([key]) => translated[key]).map(([key, text]) => [key, digest(text)]);
    writeFileSync(signatures(code), `${JSON.stringify(Object.fromEntries(signed), null, 2)}\n`);
  }
  console.log(`signed ${pages.length} pages of ${code}`);
}

if (process.argv[2] === '--stamp') {
  const [code, ...names] = process.argv.slice(3);
  if (!code) throw new Error('usage: npm run stamp -- <language> [page.mdx]...');
  sign(code, names);
}
