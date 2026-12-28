import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { galleryUiCss } from '../../../examples/nsh-gallery-ui/css.js';

const shared = new URL('../../../examples/nsh-gallery-ui/', import.meta.url);
const tokenFiles = [
  ['resolver', 'gallery.resolver.json'],
  ['base', 'gallery.base.tokens.json'],
  ['light', 'gallery.light.tokens.json'],
  ['dark', 'gallery.dark.tokens.json'],
];
const files = [
  ...tokenFiles.map(([, name]) => fileURLToPath(new URL(name, shared))),
  fileURLToPath(new URL('finishes.json', shared)),
];
const specifier = 'virtual:nsh-gallery-ui.css';
const resolved = '\0nsh-gallery-ui.css';

/** Build the website's CSS from the example component layer's data. */
export function galleryUiStyles() {
  return {
    name: 'nsh-gallery-ui-styles',
    resolveId(id) { if (id === specifier) return resolved; },
    load(id) {
      if (id !== resolved) return;
      for (const file of files) this.addWatchFile(file);
      const parsed = files.map((file) => JSON.parse(readFileSync(file, 'utf8')));
      const theme = Object.fromEntries(tokenFiles.map(([key], index) => [key, parsed[index]]));
      const finishes = parsed[tokenFiles.length];
      return galleryUiCss(theme, finishes);
    },
    handleHotUpdate(context) {
      if (!files.includes(context.file)) return;
      const module = context.server.moduleGraph.getModuleById(resolved);
      if (module) {
        context.server.moduleGraph.invalidateModule(module);
        return [module];
      }
    },
  };
}
