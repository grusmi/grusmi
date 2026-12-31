import { docsLoader, i18nLoader } from '@astrojs/starlight/loaders';
import { docsSchema, i18nSchema } from '@astrojs/starlight/schema';
import { z } from 'astro/zod';
import { defineCollection } from 'astro:content';
import english from './content/i18n/en.json';
import { idOf, withFacts } from './lib/languages.mjs';

const messages = z.object(Object.fromEntries(Object.keys(english).map((key) => [key, z.string().optional()])));

export const collections = {
  docs: defineCollection({
    loader: docsLoader({ generateId: ({ entry }) => idOf(entry) }),
    schema: (context) =>
      docsSchema({ extend: z.object({ source: z.string().optional() }) })(context).transform((data) => ({
        ...data,
        title: withFacts(data.title),
        description: data.description && withFacts(data.description),
      })),
  }),
  i18n: defineCollection({ loader: i18nLoader(), schema: i18nSchema({ extend: messages }) }),
};
