import { fromHtml } from 'hast-util-from-html';
import { matches, select, selectAll } from 'hast-util-select';
import { toMdast } from 'hast-util-to-mdast';
import { toString } from 'hast-util-to-string';
import { gfmToMarkdown } from 'mdast-util-gfm';
import { toMarkdown } from 'mdast-util-to-markdown';
import { languages, urlOf } from './languages.mjs';

const HOMES = languages.map(({ code }) => urlOf(code, ''));

const LEFT_OUT = 'h1, script, style, link, svg, button, [aria-hidden="true"], .sl-anchor-link, .sr-only, [data-live], noscript';

const element = (tagName, properties, ...children) => ({ type: 'element', tagName, properties, children });
const text = (value) => ({ type: 'text', value });
const block = (language, value) => element('pre', {}, element('code', { className: [`language-${language}`] }, text(value)));

function fileFrom(node) {
  const code = select('pre', node);
  const lines = selectAll('.ec-line', code).map((line) => toString(line).replace(/\n$/, ''));
  const title = select('figcaption .title', node);
  const name = title && toString(title);
  const written = block(code.properties.dataLanguage ?? 'text', lines.join('\n'));
  return element('div', {}, ...(name ? [element('p', {}, element('code', {}, text(name)), text(':'))] : []), written);
}

function terminalFrom(node) {
  const [command, ...output] = selectAll('pre', node).map(toString);
  return block('console', [`$ ${command}`, ...output].join('\n'));
}

function linkFrom(node, { site, path }) {
  const url = new URL(node.properties.href, new URL(path, site));
  if (url.origin === site && url.pathname.endsWith('/') && !HOMES.includes(url.pathname)) {
    return { ...node, properties: { ...node.properties, href: markdownUrl(site, url.pathname) } };
  }
  return { ...node, properties: { ...node.properties, href: url.href } };
}

function simplified(node, place) {
  if (node.type !== 'element') return node;
  if (matches('.expressive-code', node)) return fileFrom(node);
  if (matches('.terminal', node)) return terminalFrom(node);
  const children = node.children.filter((child) => child.type !== 'element' || !matches(LEFT_OUT, child)).map((child) => simplified(child, place));
  const kept = { ...node, children };
  return node.tagName === 'a' && node.properties.href ? linkFrom(kept, place) : kept;
}

export const markdownUrl = (site, path) => new URL(path === '/' ? '/index.md' : path.replace(/\/$/, '.md'), site).href;

export function pageFrom(html, { site, path }) {
  const tree = fromHtml(html);
  const title = toString(select('h1', tree)).trim();
  const description = select('meta[name="description"]', tree)?.properties.content ?? '';
  const content = simplified(select('.sl-markdown-content', tree), { site, path });
  const body = toMarkdown(toMdast(content), { extensions: [gfmToMarkdown()], bullet: '-', rule: '-' });
  const head = [`# ${title}`, description && `> ${description}`, `Source: ${new URL(path, site).href}`].filter(Boolean).join('\n\n');
  return { title, description, markdown: `${head}\n\n${body}` };
}

export function indexOf({ name, tagline, about, whole, wholeLabel, sections }) {
  const listed = sections.map(({ label, pages }) => {
    const lines = pages.map(({ title, description, url }) => `- [${title}](${url})${description ? `: ${description}` : ''}`);
    return `## ${label}\n\n${lines.join('\n')}`;
  });
  return `${[`# ${name}`, `> ${tagline}`, about, `- [${wholeLabel}](${whole})`, ...listed].join('\n\n')}\n`;
}
