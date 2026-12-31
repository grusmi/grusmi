import { execFileSync } from 'node:child_process';
import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { root } from './translations.mjs';

const CODE = 'ar-XB';
const LONGER = 1.4;
const LETTERS = 'ابتثجحخدذرزسشصضطظعغفقكلمنهوي';
const PAGES = ['index.mdx', 'what-it-is.mdx', 'project/style-guide.mdx'];
const KEPT = /(\{\{\w+\}\}|\[[A-Z_]+\]|`[^`]*`|\]\([^)]*\)|<[^>]*>|%\w+%|\{[^}]*\})/;
const code = CODE.toLowerCase();
const work = resolve(root, '.check/language');

const disguise = (word) => {
  const length = Math.ceil(word.length * LONGER);
  return Array.from({ length }, (_, index) => LETTERS[(word.codePointAt(index % word.length) + index) % LETTERS.length]).join('');
};
const translate = (text) => text.split(KEPT).map((piece, index) => (index % 2 ? piece : piece.replace(/[A-Za-z’']+/g, disguise))).join('');

function translatePage(text) {
  const [, header, body] = text.match(/^---\n([\s\S]*?)\n---\n([\s\S]*)$/);
  let inside = false;
  const lines = body.split('\n').map((line) => {
    if (line.startsWith('```')) inside = !inside;
    const isCode = inside || /^(```|import |<|:::)/.test(line.trim());
    return isCode ? line : translate(line).replace(/\]\(\//g, `](/${code}/`);
  });
  const title = header.replace(/^(title|description): (.*)$/gm, (_, key, value) => `${key}: ${JSON.stringify(translate(value.replace(/^'|'$/g, '')))}`);
  return `---\n${title}\n---\n${lines.join('\n')}`;
}

rmSync(work, { recursive: true, force: true });
mkdirSync(work, { recursive: true });
const copied = ['src', 'public', 'programs', 'refused', 'tutorial', 'scenarios', 'reference', 'astro.config.mjs', 'package.json'];
for (const name of copied) cpSync(resolve(root, name), resolve(work, 'site', name), { recursive: true });
symlinkSync(resolve(root, 'node_modules'), resolve(work, 'site/node_modules'));
cpSync(resolve(root, '../examples'), resolve(work, 'examples'), { recursive: true, filter: (path) => !path.includes('/.demo') });

const at = (...parts) => resolve(work, 'site/src', ...parts);
const languages = JSON.parse(readFileSync(at('i18n/languages.json'), 'utf8'));
writeFileSync(at('i18n/languages.json'), JSON.stringify([...languages, { code: CODE, label: disguise('Language'), dir: 'rtl' }]));
const english = JSON.parse(readFileSync(at('content/i18n/en.json'), 'utf8'));
writeFileSync(at(`content/i18n/${CODE}.json`), JSON.stringify(Object.fromEntries(Object.entries(english).map(([key, text]) => [key, translate(text)]))));
for (const page of PAGES) {
  const target = at('content/docs', code, page);
  mkdirSync(resolve(target, '..'), { recursive: true });
  writeFileSync(target, translatePage(readFileSync(at('content/docs/en', page), 'utf8')));
}

execFileSync('npx', ['astro', 'build'], { cwd: resolve(work, 'site'), env: { ...process.env, ASTRO_TELEMETRY_DISABLED: '1' }, stdio: ['ignore', 'ignore', 'inherit'] });

const built = resolve(work, 'site/dist');
const read = (path) => readFileSync(resolve(built, path), 'utf8');
const pagesOf = (folder) => readdirSync(resolve(built, folder), { recursive: true }).filter((name) => name.endsWith('.html'));
const home = read(`${code}/index.html`);
const fallback = read(`${code}/install/index.html`);
const lost = read('404.html');
const notice = JSON.parse(readFileSync(at(`content/i18n/${CODE}.json`), 'utf8'))['i18n.untranslatedContent'];
const checks = {
  'its pages are written from right to left': /<html[^>]*lang="ar-XB"[^>]*dir="rtl"/.test(home),
  'every page exists in it': pagesOf(code).length === pagesOf('es').length,
  'a page without translation shows the English one with a notice': fallback.includes(notice) && /<main[^>]*lang="en"[^>]*dir="ltr"/.test(fallback),
  'its translated pages are announced to search engines': read('index.html').includes(`hreflang="${CODE}"`),
  'a page without translation is not announced': !read('install/index.html').includes(`hreflang="${CODE}"`),
  'code keeps its direction': /<pre dir="ltr"/.test(home),
  'the page for lost readers includes it': lost.includes(`data-language="${code}"`),
  'the final site does not include it': !readFileSync(resolve(root, 'src/i18n/languages.json'), 'utf8').includes(code),
};
for (const [name, passed] of Object.entries(checks)) console.log(`${passed ? 'ok  ' : 'fail'}  ${name}`);
console.log(`built in ${relative(process.cwd(), built)}`);
process.exitCode = Object.values(checks).every(Boolean) ? 0 : 1;
