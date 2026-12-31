import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { SHAPES, UPRIGHT, headOf, neckOf } from '../src/lib/crane.mjs';
import { catalogOf, folderOf, languages, project } from '../src/lib/languages.mjs';
import { ICON, SHARE } from '../src/lib/share.mjs';
import { scene } from '../src/lib/tokens.mjs';
import { root } from './translations.mjs';

const at = (...parts) => resolve(root, ...parts);
const work = at('.check/images');
const browser = process.env.BROWSER_PATH ?? 'google-chrome';
const font = (path) => pathToFileURL(at('node_modules', path)).href;
const SERIF = font('@fontsource/young-serif/files/young-serif-latin-400-normal.woff2');
const SANS = font('@fontsource-variable/atkinson-hyperlegible-next/files/atkinson-hyperlegible-next-latin-wght-normal.woff2');

const line = (path, width) => `<path d="${path}" fill="none" stroke="${scene.foam}" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round"/>`;
const crane = `
  ${line(SHAPES.raised, 8)}${line(SHAPES.standing, 9)}
  <path d="${SHAPES.stone}" fill="${scene.red}"/>
  <path d="${SHAPES.tail}" fill="${scene.mist}"/>
  ${line(neckOf(UPRIGHT), 27)}
  <path d="${SHAPES.body}" fill="${scene.foam}"/>
  <path d="${SHAPES.wing}" fill="${scene.mist}"/>
  <g transform="${headOf(UPRIGHT)}">
    <path d="${SHAPES.beak}" fill="${scene.sun}"/><ellipse rx="26" ry="20" fill="${scene.foam}"/>
    <path d="${SHAPES.crown}" fill="${scene.red}"/><circle cx="-7" cy="-2" r="3.6" fill="${scene['night-ink']}"/>
  </g>`;

const page = (style, body, dir = 'ltr') => `<!doctype html><meta charset="utf-8"><style>
  @font-face { font-family: Display; src: url(${SERIF}); }
  @font-face { font-family: Sans; src: url(${SANS}); font-weight: 200 800; }
  * { margin: 0; box-sizing: border-box; }
  body { width: 100vw; height: 100vh; overflow: hidden; background: ${scene['night-deep']}; color: ${scene.foam}; }
  svg { position: absolute; }
  ${style}</style><body dir="${dir}">${body}`;

function sharePage({ code, dir }) {
  const catalog = catalogOf(code);
  const t = (key) => catalog[key].replaceAll('{{name}}', project.name);
  const style = `
    main { position: absolute; inset: 0 auto 0 0; width: 780px; padding: 0 0 0 72px; display: grid; align-content: center; gap: 30px; }
    b { font: 400 44px/1 Display; color: ${scene.sun}; }
    h1 { font: 400 62px/1.12 Display; }
    p { font: 500 34px/1.3 Sans; color: ${scene.mist}; }`;
  const picture = `<svg style="inset: 0" width="1200" height="630" viewBox="0 0 1200 630">
    <circle cx="965" cy="290" r="190" fill="${scene.moon}"/>
    <path d="M0 530C260 490 420 540 640 515C860 490 1000 530 1200 500V630H0Z" fill="${scene['night-hill']}"/>
    <rect y="565" width="1200" height="65" fill="${scene['night-water']}"/>
    <g transform="translate(318 45) scale(.86)">${crane}</g></svg>`;
  return page(style, `${picture}<main><b>${project.name}</b><h1>${t('home.title.agents')}<br>${t('home.title.kernel')}</h1><p>${t('tagline')} · ${new URL(project.site).host}</p></main>`, dir);
}

const symbol = readFileSync(at('public/brand/symbol.svg'), 'utf8').replace(/<style>[\s\S]*?<\/style>/, '');
const iconPage = page(`svg { inset: 14%; width: 72%; height: 72%; color: ${scene.foam}; } .stone { fill: ${scene.red}; }`, symbol);

function capture(name, html, { width, height }, target) {
  const source = resolve(work, `${name}.html`);
  writeFileSync(source, html);
  mkdirSync(dirname(target), { recursive: true });
  const options = ['--headless', '--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=1', `--user-data-dir=${resolve(work, 'profile')}`, `--window-size=${width},${height}`, `--screenshot=${target}`];
  execFileSync(browser, [...options, pathToFileURL(source).href], { stdio: 'ignore' });
  console.log(target);
}

mkdirSync(work, { recursive: true });
for (const language of languages) {
  const code = folderOf(language.code);
  capture(code, sharePage(language), SHARE, at('public/share', `${code}.png`));
}
capture('icon', iconPage, { width: 512, height: 512 }, at('public', `.${ICON}`));
rmSync(work, { recursive: true, force: true });
