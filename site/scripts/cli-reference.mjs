import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const project = JSON.parse(readFileSync(resolve(root, 'src/project.json'), 'utf8'));
const target = resolve(root, 'src/captures/cli.json');
const [binaries, mode] = process.argv.slice(2);
if (!binaries) throw new Error('usage: node scripts/cli-reference.mjs <folder of the binaries> [--check]');

const environment = { ...process.env, COLUMNS: '100', NO_COLOR: '1' };
const helpOf = (name, path) =>
  execFileSync(resolve(binaries, name), [...path, '--help'], { encoding: 'utf8', env: environment }).trimEnd();

function commandsIn(help) {
  const [, listed = ''] = help.split(/^Commands:\n/m);
  const [block] = listed.split(/\n\n/);
  return [...block.matchAll(/^ {2}([a-z][a-z-]*) /gm)].map(([, name]) => name).filter((name) => name !== 'help');
}

function describe(name, path = []) {
  const help = helpOf(name, path);
  const full = [name, ...path];
  return [{ id: full.join('-'), path: full, help }, ...commandsIn(help).flatMap((next) => describe(name, [...path, next]))];
}

const found = `${JSON.stringify([...describe(project.ctl), ...describe(project.daemon)], null, 2)}\n`;
if (mode === '--check') {
  const same = readFileSync(target, 'utf8') === found;
  console.log(same ? 'ok  the command line reference matches the binaries' : 'changed  run npm run cli');
  process.exitCode = same ? 0 : 1;
} else {
  writeFileSync(target, found);
  console.log(`wrote ${JSON.parse(found).length} commands`);
}
