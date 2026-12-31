import { project } from '../lib/languages.mjs';

const rules = ['User-agent: *', 'Content-Signal: search=yes, ai-input=yes, ai-train=yes', 'Allow: /', '', `Sitemap: ${project.site}/sitemap-index.xml`, ''];

export const GET = () => new Response(rules.join('\n'), { headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
