import { execFile } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { delimiter, extname, resolve } from 'node:path';
import { promisify } from 'node:util';
import { contrast, pairs, scene, scenePairs, themes } from '../src/lib/tokens.mjs';
import { root, translationProblems } from './translations.mjs';

const execute = promisify(execFile);
const at = (...parts) => resolve(root, ...parts);
const project = JSON.parse(readFileSync(at('src/project.json'), 'utf8'));
const binaries = resolve(process.env.BINARIES ?? at('../target/release'));
const drivers = resolve(process.env.DRIVERS ?? at('../target/drivers'));
const environment = { ...process.env, ASTRO_TELEMETRY_DISABLED: '1', NO_COLOR: '1', PATH: `${binaries}${delimiter}${process.env.PATH}` };
const PROGRAM = `.${project.extension}`;
const usesBinaries = !process.argv.includes('--without-binaries');
const LEFTOVER = /%[a-zA-Z]+%/;

const run = async (command, ...args) => {
  try {
    const { stdout } = await execute(command, args, { cwd: root, env: environment, maxBuffer: 1 << 26 });
    return { code: 0, output: stdout };
  } catch (error) {
    return { code: error.code, output: `${error.stdout ?? ''}${error.stderr ?? error.message}` };
  }
};
const filesIn = (folder, extension) =>
  readdirSync(at(folder), { recursive: true }).filter((name) => extname(name) === extension).map((name) => at(folder, name));
const tail = (text) => text.trim().split('\n').slice(-12);
const failuresIn = (text) => text.split('\n').filter((line) => line && !line.startsWith('✓'));
const plain = (text) => text.replace(/&#(x?[0-9a-f]+);/gi, (_, code) => String.fromCodePoint(code[0] === 'x' ? parseInt(code.slice(1), 16) : Number(code))).replaceAll('&amp;', '&');

async function checkPrograms() {
  const programs = [...filesIn('programs', PROGRAM), ...filesIn('tutorial', PROGRAM), ...filesIn('../examples', PROGRAM)];
  const tested = await run(project.ctl, 'test', 'programs', 'tutorial', '../examples');
  const problems = tested.code === 0 && !tested.output.includes('without cases') ? [] : failuresIn(tested.output);
  const refused = filesIn('refused', PROGRAM);
  const accepted = await Promise.all(refused.map(async (path) => ((await run(project.ctl, 'test', path)).code === 1 ? [] : [`${path} should not compile`])));
  const sources = programs.map((path) => readFileSync(path, 'utf8'));
  const extra = ['Agent using reports/, mail to send to team@example.com and ana@example.com, up to 20 actions and 2 messages, into notes:'];
  for (const path of filesIn('src/content/docs', '.mdx')) {
    for (const [, info, fragment] of readFileSync(path, 'utf8').matchAll(/^```program(.*)\n([\s\S]*?)\n```$/gm)) {
      const isKnown = info.trim() === 'fragment' && [...sources, ...extra].some((text) => text.includes(fragment));
      if (!isKnown) problems.push(`${path}: this fragment is in no tested program: ${fragment.split('\n')[0]}`);
    }
  }
  writeFileSync(at('src/captures/programs.json'), `${JSON.stringify({ count: sources.filter((text) => text.startsWith('Program ')).length })}\n`);
  return [...problems, ...accepted.flat()];
}

function checkContrast() {
  const measured = [...Object.entries(themes).map(([mode, color]) => [mode, color, pairs]), ['home', scene, scenePairs]];
  return measured.flatMap(([mode, color, wanted]) =>
    wanted.filter(([front, back, needed]) => contrast(color[front], color[back]) < needed).map(([front, back]) => `${mode}: ${front} on ${back} has too little contrast`),
  );
}

async function checkConfiguration() {
  const { code, output } = await run(project.daemon, '--check-config', '--config', at('reference/daemon.toml'));
  if (code !== 0) return tail(output);
  return JSON.parse(output).nodes.filter(({ problem }) => problem && !problem.includes('cannot use `files`')).map(({ name, problem }) => `${name}: ${problem}`);
}

function checkNames() {
  const names = [project.name, project.ctl, project.daemon];
  return ['src/content', 'src/components', 'src/pages', 'src/lib', 'src/styles'].flatMap((folder) =>
    readdirSync(at(folder), { recursive: true, withFileTypes: true })
      .filter((entry) => entry.isFile())
      .map((entry) => resolve(entry.parentPath, entry.name))
      .flatMap((path) => names.filter((name) => new RegExp(`\\b${name}\\b`).test(readFileSync(path, 'utf8'))).map((name) => `${path} writes ${name}: take it from project.json`)),
  );
}

function checkPages() {
  const problems = [];
  const pages = new Map(filesIn('dist', '.html').map((path) => [path, readFileSync(path, 'utf8')]));
  const ids = new Map([...pages].map(([path, html]) => [path, new Set([...html.matchAll(/\sid="([^"]+)"/g)].map(([, id]) => plain(id)))]));
  for (const [path, html] of pages) {
    const short = path.slice(at('dist').length);
    const visible = html.replace(/<(script|style)[\s\S]*?<\/\1>/g, '').replace(/<code>&#37;ctl&#37;<\/code>|<code>%ctl%<\/code>/g, '');
    if (LEFTOVER.test(visible.replace(/href="[^"]*"/g, ''))) problems.push(`${short} has a fact without its value: ${visible.match(LEFTOVER)[0]}`);
    for (const [, name, value] of html.matchAll(/<(?:script|img|iframe|source|video|audio|link)\b[^>]*?\s(src|href)="(https?:[^"]+|\/\/[^"]+)"/g)) {
      if (!value.startsWith(project.site)) problems.push(`${short} loads something from outside: ${name} ${value}`);
    }
    const [, image] = html.match(/<meta property="og:image" content="([^"]+)"/) ?? [];
    if (short !== '/404.html' && !(image && existsSync(at('dist', `.${new URL(image).pathname}`)))) problems.push(`${short} has no image to share`);
    if (!/<html[^>]*\slang="[^"]+"/.test(html) || !/<html[^>]*\sdir="(ltr|rtl)"/.test(html)) problems.push(`${short} has no language or direction`);
    for (const [, href] of html.matchAll(/<a\b[^>]*?\shref="([^"]+)"/g)) {
      const url = new URL(plain(href), new URL(short.replace(/index\.html$/, ''), 'http://site'));
      if (url.origin !== 'http://site') continue;
      const folder = at('dist', `.${decodeURIComponent(url.pathname)}`);
      const target = extname(folder) ? folder : resolve(folder, 'index.html');
      if (!existsSync(target)) problems.push(`${short} links to ${href}, which does not exist`);
      else if (url.hash && !ids.get(target)?.has(decodeURIComponent(url.hash.slice(1)))) problems.push(`${short} links to ${href}, a heading that does not exist`);
    }
  }
  for (const path of [...filesIn('dist', '.css'), ...filesIn('dist', '.svg')]) {
    if (/url\(["']?(https?:)?\/\//.test(readFileSync(path, 'utf8'))) problems.push(`${path} loads something from outside`);
  }
  return problems;
}

function checkTextVersion() {
  const texts = new Map([...filesIn('dist', '.md'), ...filesIn('dist', '.txt')].map((path) => [path, readFileSync(path, 'utf8')]));
  const problems = [];
  for (const [path, text] of texts) {
    const short = path.slice(at('dist').length);
    const facts = text.replace(/`[^`\n]*`/g, '').match(LEFTOVER);
    if (facts) problems.push(`${short} has a fact without its value: ${facts[0]}`);
    if (/<\/?(div|span|figure|svg)\b/.test(text)) problems.push(`${short} still has HTML`);
    for (const [, page] of text.matchAll(new RegExp(`\\]\\(${project.site}(/[^)#\\s]*)`, 'g'))) {
      if (!existsSync(at('dist', `.${page}`))) problems.push(`${short} links to ${page}, which does not exist`);
    }
  }
  return texts.size > 0 ? problems : ['the text version was not written'];
}

async function checkBuild() {
  const { code, output } = await run('npx', 'astro', 'build');
  return code === 0 ? [...checkPages(), ...checkTextVersion()] : tail(output);
}

async function checkCommand(command, ...args) {
  const { code, output } = await run(command, ...args);
  return code === 0 ? [] : tail(output);
}

async function report(name, work) {
  const problems = await work;
  console.log(`${problems.length ? 'fail' : 'ok  '}  ${name}`);
  for (const problem of problems) console.log(`      ${problem}`);
  return problems.length === 0;
}

const needed = [resolve(binaries, project.ctl), resolve(binaries, project.daemon), resolve(drivers, project.launcher)];
const absent = usesBinaries ? needed.filter((path) => !existsSync(path)) : [];
if (absent.length) {
  console.error(`these are missing: ${absent.join(', ')}\nbuild them first, say where they are with BINARIES and DRIVERS, or run npm run check:site`);
  process.exit(2);
}

const programs = usesBinaries ? checkPrograms() : Promise.resolve([]);
const translations = translationProblems();
const withBinaries = () => [
  report('programs compile and pass their tests', programs),
  report('example configuration is valid', checkConfiguration()),
  report('command line reference matches the binaries', checkCommand('node', 'scripts/cli-reference.mjs', binaries, '--check')),
  report('captured output is what the binaries print', checkCommand('python3', 'scripts/capture.py', '--check', '--binaries', binaries, '--drivers', drivers)),
];
const results = await Promise.all([
  ...(usesBinaries ? withBinaries() : []),
  report('site builds, links work, nothing comes from outside', programs.then(checkBuild)),
  report('translations are complete and up to date', translations.map(({ text }) => text)),
  report('colors have enough contrast', checkContrast()),
  report('home page scene and text version keep their rules', checkCommand('node', '--test', 'tests/*.test.mjs')),
  report('names come from project.json', checkNames()),
]);
process.exitCode = results.every(Boolean) ? 0 : 1;
