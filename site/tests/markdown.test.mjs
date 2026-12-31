import assert from 'node:assert/strict';
import { test } from 'node:test';
import { indexOf, pageFrom } from '../src/lib/markdown.mjs';

const SITE = 'https://example.com';
const page = (content) => `<!doctype html><html lang="en"><head><meta name="description" content="What &amp; why"></head><body>
<h1 id="_top">A page</h1><div class="sl-markdown-content">${content}</div><footer><p>not this</p></footer></body></html>`;
const textOf = (content) => pageFrom(page(content), { site: SITE, path: '/es/page/' }).markdown;

test('a page starts with its title, its description and its address', () => {
  const found = pageFrom(page('<p>Hello <a href="/es/install/#step">you</a>.</p>'), { site: SITE, path: '/es/page/' });
  assert.equal(found.title, 'A page');
  assert.equal(found.description, 'What & why');
  assert.equal(found.markdown, '# A page\n\n> What & why\n\nSource: https://example.com/es/page/\n\nHello [you](https://example.com/es/install.md).\n');
});

test('links out of the site and to files stay as they are', () => {
  assert.match(textOf('<p><a href="https://other.org/x/">x</a> <a href="/brand/symbol.svg">y</a></p>'), /\(https:\/\/other\.org\/x\/\).*\(https:\/\/example\.com\/brand\/symbol\.svg\)/);
});

test('decoration and controls are left out', () => {
  const text = textOf('<h1>A page</h1><div class="sl-heading-wrapper"><h2 id="a">Steps</h2><a class="sl-anchor-link" href="#a"><span class="sr-only">Section Steps</span></a></div><p>One<svg><title>no</title></svg><button>Copy</button><span aria-hidden="true">*</span></p><div data-live><p>Step</p></div><noscript><p>no</p></noscript><script>no()</script>');
  assert.match(text, /## Steps\n\nOne\n$/);
});

test('a file keeps its name, its language and its lines', () => {
  const line = (text) => `<div class="ec-line"><div class="code">${text}</div></div>`;
  const text = textOf(`<div class="expressive-code"><figure class="frame has-title"><figcaption class="header"><span class="title">a.grus</span></figcaption><pre data-language="program"><code>${line('<span>Read</span> x')}${line('\n')}${line('<span class="indent">  </span>Tell {y}')}</code></pre></figure></div>`);
  assert.match(text, /`a\.grus`:\n\n```program\nRead x\n\n {2}Tell \{y\}\n```\n$/);
});

test('a terminal shows the command and what it prints', () => {
  const text = textOf('<site-terminal class="terminal"><div class="terminal-command"><pre><code>run it</code></pre><button>Copy</button></div><div class="terminal-output"><pre><code>one\n<span>✓</span> two</code></pre></div></site-terminal>');
  assert.match(text, /```console\n\$ run it\none\n✓ two\n```\n$/);
});

test('tables are written as tables', () => {
  assert.match(textOf('<table><thead><tr><th>Key</th><th>What</th></tr></thead><tbody><tr><td><code>a|b</code></td><td>x</td></tr></tbody></table>'), /\| Key\s+\| What \|\n\|[ -]+\|[ -]+\|\n\| `a\\\|b` \| x\s+\|/);
});

test('the index lists every section with its pages', () => {
  const index = indexOf({
    name: 'Thing', tagline: 'A thing', about: 'It does things.', whole: `${SITE}/llms-full.txt`, wholeLabel: 'Everything in one file',
    sections: [{ label: 'Start', pages: [{ title: 'Install', description: 'How to.', url: `${SITE}/install.md` }] }],
  });
  assert.equal(index, `# Thing\n\n> A thing\n\nIt does things.\n\n- [Everything in one file](${SITE}/llms-full.txt)\n\n## Start\n\n- [Install](${SITE}/install.md): How to.\n`);
});

test('a link to a home page stays, because it has no text version', () => {
  assert.match(textOf('<p><a href="https://example.com/">x</a> <a href="/es/">y</a></p>'), /\(https:\/\/example\.com\/\) \[y\]\(https:\/\/example\.com\/es\/\)/);
});
