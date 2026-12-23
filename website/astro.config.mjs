import { readFileSync } from 'node:fs';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

const sqlmGrammar = JSON.parse(
  readFileSync(
    new URL('../editors/vscode/syntaxes/sqlm.tmLanguage.json', import.meta.url),
    'utf8',
  ),
);

export default defineConfig({
  site: 'https://sqlm.somethingsomething.io',
  integrations: [
    starlight({
      title: 'sqlm',
      description: 'Typed, modular SQL with packages for Postgres.',
      favicon: '/favicon.svg',
      logo: {
        light: './src/assets/wordmark-light.svg',
        dark: './src/assets/wordmark-dark.svg',
        replacesTitle: true,
      },
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/mostlind/sqlm' },
      ],
      customCss: ['./src/styles/custom.css'],
      expressiveCode: {
        themes: ['github-dark-default', 'github-light-default'],
        shiki: {
          langs: [
            {
              ...sqlmGrammar,
              name: 'sqlm',
            },
          ],
        },
        styleOverrides: {
          borderRadius: '0.5rem',
          codeFontFamily:
            "ui-monospace, 'SF Mono', 'JetBrains Mono', 'Fira Code', Menlo, Monaco, Consolas, monospace",
        },
      },
      sidebar: [
        {
          label: 'Start Here',
          items: [
            { label: 'Installation', slug: 'getting-started/installation' },
            { label: 'Quickstart', slug: 'getting-started/quickstart' },
          ],
        },
        {
          label: 'Language Guide',
          items: [
            { label: 'Modules & Definitions', slug: 'language/modules-and-definitions' },
            { label: 'Types & Tables', slug: 'language/types-and-tables' },
            { label: 'Postgres Built-ins', slug: 'language/postgres-builtins' },
          ],
        },
        {
          label: 'Packages',
          items: [
            { label: 'Using Packages', slug: 'packages/using-packages' },
            { label: 'Authoring Packages', slug: 'packages/authoring-packages' },
            { label: 'Publishing to the Registry', slug: 'packages/publishing-to-the-registry' },
          ],
        },
        {
          label: 'Tooling & Reference',
          items: [
            { label: 'Code Generation', slug: 'tooling/codegen' },
            { label: 'Editor & LSP', slug: 'tooling/editor-lsp' },
            { label: 'CLI & sqlm.toml Reference', slug: 'reference/cli-and-config' },
          ],
        },
      ],
    }),
  ],
});
