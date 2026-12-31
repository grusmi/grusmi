import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { folderOf, source } from './languages.mjs';

export const SHARE = { width: 1200, height: 630 };
export const ICON = '/brand/icon.png';

const imageOf = (code) => `/share/${folderOf(code)}.png`;

export const sharePath = (code) => (existsSync(resolve('public', `.${imageOf(code)}`)) ? imageOf(code) : imageOf(source));

export function structuredData({ project, lang, title, description, image, icon, home, url, isHome }) {
  const organization = { '@type': 'Organization', '@id': `${project.site}/#organization`, name: project.name, url: project.site, logo: icon, email: project.contact, sameAs: [project.repository] };
  const site = { '@type': 'WebSite', '@id': `${home}#website`, name: project.name, url: home, inLanguage: lang, publisher: { '@id': organization['@id'] } };
  const software = {
    '@type': 'SoftwareApplication',
    '@id': `${project.site}/#software`,
    name: project.name,
    description,
    url: home,
    image,
    applicationCategory: 'DeveloperApplication',
    operatingSystem: 'Linux',
    license: `${project.repository}/blob/main/LICENSE`,
    isAccessibleForFree: true,
    offers: { '@type': 'Offer', price: 0, priceCurrency: 'USD' },
    publisher: { '@id': organization['@id'] },
  };
  const article = {
    '@type': 'TechArticle',
    headline: title,
    description,
    url,
    image,
    inLanguage: lang,
    isPartOf: { '@id': site['@id'] },
    about: { '@id': software['@id'] },
    publisher: { '@id': organization['@id'] },
  };
  const graph = [organization, site, isHome ? software : article];
  return JSON.stringify({ '@context': 'https://schema.org', '@graph': graph }).replaceAll('<', '\\u003c');
}
