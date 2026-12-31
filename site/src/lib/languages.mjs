import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import languages from '../i18n/languages.json' with { type: 'json' };
import navigation from '../navigation.json' with { type: 'json' };
import project from '../project.json' with { type: 'json' };

export { languages, navigation, project };
export const source = languages[0].code;

export const folderOf = (code) => code.toLowerCase();

export const catalogOf = (code) =>
  JSON.parse(readFileSync(resolve('src/content/i18n', `${code}.json`), 'utf8'));

export const locales = Object.fromEntries(
  languages.map(({ code, label, dir }) => [code === source ? 'root' : folderOf(code), { label, lang: code, dir }]),
);

export function pageOf(path) {
  const [code, ...rest] = path.replace(/\.mdx?$/, '').split('/');
  const page = rest.join('/').replace(/(^|\/)index$/, '');
  return { code, page };
}

export function idOf(path) {
  const { code, page } = pageOf(path);
  return code === source ? page || 'index' : [folderOf(code), page].filter(Boolean).join('/');
}

export function urlOf(code, page) {
  return `/${[code === source ? '' : folderOf(code), page].filter(Boolean).join('/')}/`.replace('//', '/');
}

export const isHome = ({ id, locale }) => id === '' || id === 'index' || id === locale;

export const hasOwnTitle = (route) => isHome(route) || route.id.replace(/^.*\//, '') === 'how-it-works';

export function withFacts(text) {
  return text.replace(/%([a-zA-Z]+)%/g, (token, name) => (project[name] == null ? token : String(project[name])));
}

export function sidebar() {
  return navigation.map(({ key, pages }) => ({
    label: catalogOf(source)[key],
    translations: Object.fromEntries(
      languages.flatMap(({ code }) => {
        const label = catalogOf(code)[key];
        return label ? [[code, label]] : [];
      }),
    ),
    items: pages.map((slug) => ({ slug })),
  }));
}
