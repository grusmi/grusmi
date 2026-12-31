const files = import.meta.glob<string>(
  [
    '../../{programs,tutorial,refused,reference}/**/*.*',
    '../../scenarios/files/*.*',
    '../../../examples/**/*.{grus,g,toml,rs}',
    '!../../../examples/**/.*/**',
  ],
  { query: '?raw', import: 'default', eager: true },
);

export function textOf(path: string) {
  const text = files[path.startsWith('examples/') ? `../../../${path}` : `../../${path}`];
  if (text === undefined) throw new Error(`there is no file ${path}`);
  return text.trimEnd();
}
