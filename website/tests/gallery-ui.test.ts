import { expect, test } from 'bun:test';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { inlineGalleryUi } from '../src/lib/inline-gallery-ui';
import { galleryUiCss, resolvedTokens } from '../../examples/nsh-gallery-ui/css.js';

const root = join(import.meta.dir, '../..');
const shared = join(root, 'examples/nsh-gallery-ui');
// As the playground collects them: every module of the shared UI, its
// subdirectories (`look/`) included, but its tests.
const realSources = Object.fromEntries([
  ...readdirSync(shared, { recursive: true, encoding: 'utf8' })
    .filter((name) => /\.(?:ts|tsx|json)$/.test(name) && !name.startsWith('tests/') && !name.split('/').some((part) => part.startsWith('.')))
    .map((name) => [`examples/nsh-gallery-ui/${name}`, readFileSync(join(shared, name), 'utf8')]),
  ['website/demos/palette.ts', readFileSync(join(root, 'website/demos/palette.ts'), 'utf8')],
]);

test('shared UI imports keep module scopes, aliases, re-exports and live token reads', () => {
  const sources = {
    'examples/nsh-gallery-ui/gallery.resolver.json': '{"version":"2025.10"}',
    'examples/nsh-gallery-ui/gallery.base.tokens.json': '{}',
    'examples/nsh-gallery-ui/gallery.light.tokens.json': '{}',
    'examples/nsh-gallery-ui/gallery.dark.tokens.json': '{}',
    'website/demos/palette.ts': 'export { current as ui } from "../../examples/nsh-gallery-ui/palette";',
    'examples/nsh-gallery-ui/palette.ts': [
      'import { token as readToken } from "nsh";',
      'import { value as suffix } from "./other";',
      'const value = "own scope";',
      'export function current() { return value + readToken() + suffix; }',
    ].join('\n'),
    'examples/nsh-gallery-ui/other.ts': 'export const value = "other scope";',
  };
  const source = 'import { ui as current } from "./palette";\nreturn current;';
  const code = inlineGalleryUi(source, sources)
    .replace(/^import \* as (\w+) from "nsh";$/gm, 'const $1 = host;')
    .replace('import { setup as __nshGallerySetup } from "nsh:rt";', 'const __nshGallerySetup = setup;');
  let token = ' dark ';
  let applied: unknown = 'unset';
  const current = new Function('host', 'setup', code)(
    { token: () => token },
    (_tailwind: unknown, theme: unknown) => { applied = theme; },
  );
  expect(current()).toBe('own scope dark other scope');
  token = ' light ';
  expect(current()).toBe('own scope light other scope');
  expect(applied).toBeNull();
});

test('every real palette-based demo can include the shared UI and its theme', () => {
  for (const name of readdirSync(join(root, 'website/demos')).filter((name) => name.endsWith('.tsx'))) {
    const source = readFileSync(join(root, 'website/demos', name), 'utf8');
    const inlined = inlineGalleryUi(source, realSources);
    expect(inlined).not.toMatch(/^import\s.*from\s*["']\.\/palette["']/m);
    if (inlined !== source) {
      expect(inlined).toContain('__nshGallerySetup(null,');
      expect(inlined).not.toMatch(/^import\s.*from\s*["']\.\.\/.*nsh-gallery-ui/m);
    }
  }
});

test('the shared looks in look/ inline with the demos that use them', () => {
  const source = 'import { buttonLook, buttonLabel, iconButtonLook } from "./palette";\nmount(() => null);';
  const inlined = inlineGalleryUi(source, realSources);
  // look/button.ts is its own scope, reached through demo.ts's re-exports.
  expect(inlined).toContain('const TOUCH_TARGET = 44;');
  expect(inlined).toMatch(/buttonLook: __nshGalleryModule\d+\.buttonLook/);
  expect(inlined).toContain('const { buttonLook: buttonLook, buttonLabel: buttonLabel, iconButtonLook: iconButtonLook } =');
});

test('the menu and overlay looks inline with their parts and the popup surface', () => {
  const source = 'import { backdrop, menuPopup, menuItemLook, popoverLook, SubmenuRow, toastActionLook } from "./palette";\nmount(() => null);';
  const inlined = inlineGalleryUi(source, realSources);
  // look/menu.tsx and look/overlay.ts are scopes of their own, with the
  // popup surface, the icons and the button look they build on.
  expect(inlined).toContain('function menuPopup(');
  expect(inlined).toContain('function popInStyles(');
  expect(inlined).toContain('function popoverLook(');
  expect(inlined).toContain('const popupSurface = ');
  expect(inlined).toMatch(/menuItemLook: __nshGalleryModule\d+\.menuItemLook/);
  expect(inlined).toMatch(/backdrop: __nshGalleryModule\d+\.backdrop/);
  expect(inlined).not.toMatch(/^(?:import|export)\s.*from\s*["']\.\.?\//m);
});

test('the surface, choice and tab looks inline with the demos that use them', () => {
  const source = 'import { CheckboxMark, listRow, sectionSurface, tabsLook } from "./palette";\nmount(() => null);';
  const inlined = inlineGalleryUi(source, realSources);
  // look/choice.tsx, look/surface.tsx and look/tabs.tsx: modules with JSX of their own.
  expect(inlined).toContain('const MARK_WEIGHT = 3.2;');
  expect(inlined).toContain('const ROW_BLEED =');
  expect(inlined).toMatch(/tabsLook: __nshGalleryModule\d+\.tabsLook/);
  expect(inlined).not.toMatch(/^import\s.*from\s*["']\.\.?\//m);
});

test('the field and listbox looks inline with the demos that use them', () => {
  const source = 'import { datePickerLook, field, otpCellLook, Picker } from "./palette";\nmount(() => null);';
  const inlined = inlineGalleryUi(source, realSources);
  // look/field.tsx and look/listbox.tsx: JSX of their own; `nsh/base`'s types are only types.
  expect(inlined).toContain('const STEP_GLYPHS =');
  expect(inlined).toContain('const WEEKDAYS =');
  expect(inlined).toMatch(/Picker: __nshGalleryModule\d+\.Picker/);
  expect(inlined).not.toMatch(/^import\s.*from\s*["']\.\.?\//m);
});

test('the control families\' looks in look/ inline, their .tsx parts included', () => {
  const source =
    'import { progressLook, DisclosureChevron, LinkText, paginationItemClass, plotGrid, DockTab, richEditorClasses, photoUrl, scrollbarTheme } from "./palette";\nmount(() => null);';
  const inlined = inlineGalleryUi(source, realSources);
  expect(inlined).not.toMatch(/^import\s.*from\s*["'](?:\.\/|\.\.\/).*["']/m);
  for (const name of ['progressLook', 'DisclosureChevron', 'LinkText', 'paginationItemClass', 'plotGrid', 'DockTab', 'richEditorClasses', 'photoUrl', 'scrollbarTheme']) {
    expect(inlined).toMatch(new RegExp(`${name}: __nshGalleryModule\\d+\\.${name}`));
  }
  // Each family is its own scope: their private helpers do not collide.
  expect(inlined).toContain('const slide =');
  expect(inlined).toContain('const pageItem =');
});

test('a demo with only native NSH imports stays as written', () => {
  const source = 'import { mount, Text } from "nsh"; mount(() => <Text>hello</Text>);';
  expect(inlineGalleryUi(source, {})).toBe(source);
});

test('HTML and native examples share complete palettes and surface finishes', () => {
  const theme = {
    resolver: JSON.parse(readFileSync(join(shared, 'gallery.resolver.json'), 'utf8')),
    base: JSON.parse(readFileSync(join(shared, 'gallery.base.tokens.json'), 'utf8')),
    light: JSON.parse(readFileSync(join(shared, 'gallery.light.tokens.json'), 'utf8')),
    dark: JSON.parse(readFileSync(join(shared, 'gallery.dark.tokens.json'), 'utf8')),
  };
  const finishes = JSON.parse(readFileSync(join(shared, 'finishes.json'), 'utf8'));
  // W3C DTCG 2025.10 resolver: its dark values are `colorMode`'s `dark`
  // context, over tokens declared in `gallery.base.tokens.json`.
  expect(theme.resolver.version).toBe('2025.10');
  const colorMode = theme.resolver.modifiers.colorMode;
  expect(colorMode.default).toBe('light');
  expect(Object.keys(theme.light).filter((key) => !key.startsWith('$'))).toEqual([]);
  const tokenKeys = Object.keys(theme.base).filter((key) => !key.startsWith('$'));
  expect(tokenKeys).toHaveLength(67);
  const darkKeys = Object.keys(theme.dark).filter((key) => !key.startsWith('$'));
  expect(darkKeys).toHaveLength(47);
  for (const name of darkKeys) expect(theme.base[name]).toBeDefined();
  expect(Object.keys(finishes.light).sort()).toEqual(Object.keys(finishes.dark).sort());
  const dark = resolvedTokens(theme, 'dark');
  const light = resolvedTokens(theme, 'light');
  expect(light.background).toBe(theme.base.background.$value.hex);
  expect(dark.background).toBe(theme.dark.background.$value.hex);
  // References resolve after the context: `card-foreground` is `{foreground}`.
  expect(theme.base['card-foreground'].$value).toBe('{foreground}');
  expect(dark['card-foreground']).toBe(theme.dark.foreground.$value.hex);
  expect(light['card-foreground']).toBe(theme.base.foreground.$value.hex);
  const css = galleryUiCss(theme, finishes);
  expect(css).toContain(`--nsh-gallery-background: ${dark.background};`);
  expect(css).toContain(`--nsh-gallery-background: ${light.background};`);
  expect(css).toContain(`--nsh-gallery-card-foreground: ${dark.foreground};`);
  expect(css).toContain(`--nsh-gallery-radius-card: ${theme.base['radius-card'].$value}px;`);
  expect(css).toContain(`--nsh-gallery-finish-card-box-shadow: ${finishes.dark.card.boxShadow};`);
  expect(css).toContain(`--nsh-gallery-finish-card-box-shadow: ${finishes.light.card.boxShadow};`);
  // Each appearance declares every token.
  for (const block of css.split(/\n(?=html\.light)/)) {
    for (const name of tokenKeys) expect(block).toContain(`--nsh-gallery-${name}: `);
  }
  const defined = new Set([...css.matchAll(/(--nsh-gallery-[\w-]+):/g)].map((match) => match[1]));
  for (const reference of css.matchAll(/var\((--nsh-gallery-[\w-]+)/g)) {
    expect(defined.has(reference[1])).toBe(true);
  }
});
