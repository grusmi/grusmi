import assert from 'node:assert/strict';
import { test } from 'node:test';
import { sharePath, structuredData } from '../src/lib/share.mjs';

const project = { name: 'Name', site: 'https://example.com', repository: 'https://code.example/name', contact: 'hello@example.com' };
const page = { project, lang: 'es', title: 'A </script> title', description: 'What', image: 'https://example.com/share/es.png', icon: 'https://example.com/brand/icon.png', home: 'https://example.com/es/', url: 'https://example.com/es/install/', isHome: false };
const typesIn = (text) => JSON.parse(text)['@graph'].map((item) => item['@type']);

test('the home page describes the software and the rest an article', () => {
  assert.deepEqual(typesIn(structuredData({ ...page, isHome: true })), ['Organization', 'WebSite', 'SoftwareApplication']);
  assert.deepEqual(typesIn(structuredData(page)), ['Organization', 'WebSite', 'TechArticle']);
});

test('a title cannot close the script', () => {
  const text = structuredData(page);
  assert.ok(!text.includes('</script'));
  assert.equal(JSON.parse(text)['@graph'][2].headline, page.title);
});

test('a language without its own image shares the one in English', () => {
  assert.equal(sharePath('es'), '/share/es.png');
  assert.equal(sharePath('xx'), '/share/en.png');
});
