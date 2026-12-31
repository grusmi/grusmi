import { defineRouteMiddleware } from '@astrojs/starlight/route-data';
import { getCollection } from 'astro:content';
import commands from './captures/cli.json';
import { markdownUrl } from './lib/markdown.mjs';
import { idOf, languages, project, source, urlOf } from './lib/languages.mjs';
import { ICON, SHARE, sharePath, structuredData } from './lib/share.mjs';

const translated = new Set((await getCollection('docs')).map(({ id }) => id));
const REMEMBERED_HOME = `{const l=localStorage.getItem('language');if(l&&l!=='${source}'&&!document.referrer.startsWith(location.origin))location.replace('/'+l+'/')}`;

const absolute = (path: string) => (project.site ? new URL(path, project.site).href : path);

export const onRequest = defineRouteMiddleware((context) => {
  const route = context.locals.starlightRoute;
  const page = route.id.replace(new RegExp(`^${route.locale ?? ''}(/|$)`), '').replace(/^index$/, '');
  if (route.id === '404') return;

  const existing = languages.filter(({ code }) => translated.has(idOf(`${code}/${page || 'index'}`)));
  route.head = route.head.filter(({ attrs }) => attrs?.rel !== 'alternate');
  for (const { code } of existing) {
    route.head.push({ tag: 'link', attrs: { rel: 'alternate', hreflang: code, href: absolute(urlOf(code, page)) }, content: '' });
  }
  route.head.push({ tag: 'link', attrs: { rel: 'alternate', hreflang: 'x-default', href: absolute(urlOf(source, page)) }, content: '' });

  if (page !== '') {
    const href = markdownUrl(new URL(project.site).origin, `/${route.id}/`);
    route.head.push({ tag: 'link', attrs: { rel: 'alternate', type: 'text/markdown', href }, content: '' });
  }

  const tagline = context.locals.t('tagline');
  if (page === '') {
    route.entry.data.title = tagline;
    route.head = route.head.map((tag) =>
      tag.tag === 'title' ? { ...tag, content: `${project.name} · ${tagline}` } : tag,
    );
  }
  const { lang } = route;
  const title = page === '' ? `${project.name} · ${tagline}` : route.entry.data.title;
  const description = route.entry.data.description ?? tagline;
  const image = absolute(sharePath(lang));
  route.head = route.head.filter(({ attrs }) => !['og:title', 'og:type'].includes(String(attrs?.property)));
  const properties = {
    'og:title': title,
    'og:type': page === '' ? 'website' : 'article',
    'og:image': image,
    'og:image:width': SHARE.width,
    'og:image:height': SHARE.height,
    'og:image:alt': `${project.name}. ${context.locals.t('home.title.programs')} ${context.locals.t('home.title.kernel', { name: project.name })}`,
  };
  for (const [property, content] of Object.entries(properties)) {
    route.head.push({ tag: 'meta', attrs: { property, content: String(content) }, content: '' });
  }
  const data = structuredData({ project, lang, title, description, image, icon: absolute(ICON), home: absolute(urlOf(lang, '')), url: absolute(`/${route.id}/`.replace(/^\/(index)?\/$/, '/')), isHome: page === '' });
  route.head.push({ tag: 'script', attrs: { type: 'application/ld+json' }, content: data });
  if (page === '' && !route.locale) {
    route.head.unshift({ tag: 'script', attrs: {}, content: REMEMBERED_HOME });
  }
  if (page === 'reference/cli' && route.toc) {
    route.toc.items.push(
      ...commands
        .filter(({ path }) => path.length <= 2)
        .map(({ path, id }) => ({ depth: 2, slug: id, text: path.join(' '), children: [] })),
    );
  }
});
