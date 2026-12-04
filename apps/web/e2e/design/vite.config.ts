// SPDX-License-Identifier: AGPL-3.0-or-later
// The design-capture build: the web app as shipped, except that the `de`
// catalogue is replaced by the pseudo-German one (see `pseudo.ts`), so a
// German browser gets long text. It writes `dist-design/`, never `dist/`.
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
import { defineConfig, type Plugin } from 'vite';
import english from '../../src/i18n/locales/en.json' with { type: 'json' };
import { pseudoCatalogue } from './pseudo';

const root = fileURLToPath(new URL('../..', import.meta.url));

function pseudoGerman(): Plugin {
  return {
    name: 'solde-pseudo-german',
    enforce: 'pre',
    load(id) {
      if (!id.replaceAll('\\', '/').endsWith('/src/i18n/locales/de.json')) {
        return null;
      }
      return JSON.stringify(pseudoCatalogue(english));
    },
  };
}

export default defineConfig({
  root,
  base: './',
  plugins: [pseudoGerman(), react()],
  build: { outDir: 'dist-design', emptyOutDir: true },
});
