import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';
import { readFileSync } from 'node:fs';
import { languages, locales, project, sidebar, withFacts } from './src/lib/languages.mjs';
import { textVersion } from './src/lib/text-version.mjs';
import { codeTheme } from './src/lib/tokens.mjs';

const grammar = JSON.parse(readFileSync(new URL('./src/lib/program.tmLanguage.json', import.meta.url), 'utf8'));

const facts = {
  name: 'project-facts',
  enforce: 'pre',
  transform(code, id) {
    return id.split('?')[0].endsWith('.mdx') ? { code: withFacts(code), map: null } : undefined;
  },
};

export default defineConfig({
  site: project.site ?? undefined,
  trailingSlash: 'always',
  devToolbar: { enabled: false },
  vite: { plugins: [facts] },
  integrations: [
    starlight({
      title: Object.fromEntries(languages.map(({ code }) => [code, project.name])),
      titleDelimiter: '·',
      locales,
      defaultLocale: 'root',
      favicon: '/brand/symbol.svg',
      disable404Route: true,
      sidebar: sidebar(),
      tableOfContents: { minHeadingLevel: 2, maxHeadingLevel: 3 },
      routeMiddleware: './src/route-data.ts',
      customCss: ['./src/styles/tokens.css', './src/styles/fonts.css', './src/styles/site.css'],
      components: {
        SiteTitle: './src/components/SiteTitle.astro',
        LanguageSelect: './src/components/LanguageSelect.astro',
        Footer: './src/components/Footer.astro',
        PageTitle: './src/components/PageTitle.astro',
        ThemeSelect: './src/components/ThemeSelect.astro',
        SocialIcons: './src/components/HomeLinks.astro',
      },
      expressiveCode: {
        themes: [codeTheme('dark'), codeTheme('light')],
        useStarlightDarkModeSwitch: true,
        useStarlightUiThemeColors: false,
        shiki: { langs: [grammar] },
        defaultProps: { overridesByLang: { 'bash,sh,shell,console': { frame: 'none' } } },
        styleOverrides: {
          borderRadius: 'var(--corner)',
          borderColor: 'var(--rule)',
          codeFontFamily: 'var(--font-code)',
          codeFontSize: 'var(--text-small)',
          uiFontFamily: 'var(--font-text)',
          frames: {
            shadowColor: 'transparent',
            frameBoxShadowCssValue: 'none',
            editorTabBarBackground: 'var(--surface)',
          },
        },
      },
    }),
    textVersion,
  ],
});
