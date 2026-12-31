import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { catalogOf, languages, navigation, project, source, urlOf } from './languages.mjs';
import { indexOf, markdownUrl, pageFrom } from './markdown.mjs';

const site = new URL(project.site).origin;

function writeLanguage(folder, code) {
  const catalog = catalogOf(code);
  const english = catalogOf(source);
  const t = (key) => (catalog[key] ?? english[key]).replace(/\{\{(\w+)\}\}/g, (_, name) => project[name]);
  const write = (path, text) => {
    const target = resolve(folder, `.${path}`);
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, text);
  };
  const texts = [];
  const sections = navigation.map(({ key, pages }) => ({
    label: t(key),
    pages: pages.map((page) => {
      const path = urlOf(code, page);
      const url = markdownUrl(site, path);
      const { title, description, markdown } = pageFrom(readFileSync(resolve(folder, `.${path}index.html`), 'utf8'), { site, path });
      write(new URL(url).pathname, markdown);
      texts.push(markdown);
      return { title, description, url };
    }),
  }));
  const home = urlOf(code, '');
  const whole = `${home}llms-full.txt`;
  write(whole, texts.join('\n---\n\n'));
  write(`${home}llms.txt`, indexOf({ name: project.name, tagline: t('tagline'), about: t('home.what'), whole: new URL(whole, site).href, wholeLabel: t('llms.whole'), sections }));
}

export const textVersion = {
  name: 'text-version',
  hooks: {
    'astro:build:done': ({ dir }) => languages.forEach(({ code }) => writeLanguage(fileURLToPath(dir), code)),
  },
};
