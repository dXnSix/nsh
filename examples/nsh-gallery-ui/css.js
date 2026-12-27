// The HTML website consumes the same data as NSH's example components.
// This module has no NSH runtime dependency: Vite uses it while building CSS.

const prefix = '--nsh-gallery-';
const references = (value) => value.replace(/var\(\s*--([\w-]+)/g, `var(${prefix}$1`);
const kebab = (name) => name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);
const reference = (value) => (typeof value === 'string' ? /^\{([^{}]+)\}$/.exec(value)?.[1] : undefined);

function dtcgColorToHex(value) {
  const base = typeof value.hex === 'string'
    ? value.hex.toLowerCase()
    : `#${value.components
        .slice(0, 3)
        .map((c) => Math.max(0, Math.min(255, Math.round(c * 255))).toString(16).padStart(2, '0'))
        .join('')}`;
  if (typeof value.alpha === 'number' && value.alpha < 1) {
    const a = Math.max(0, Math.min(255, Math.round(value.alpha * 255))).toString(16).padStart(2, '0');
    return `${base}${a}`;
  }
  return base;
}

function mergeContextTokens(theme, context) {
  const merged = {};
  const docs = {
    'gallery.base.tokens.json': theme.base,
    'gallery.light.tokens.json': theme.light,
    'gallery.dark.tokens.json': theme.dark,
  };
  const apply = (doc) => {
    if (!doc) return;
    for (const [name, entry] of Object.entries(doc)) {
      if (name.startsWith('$') || typeof entry !== 'object' || entry === null) continue;
      merged[name] = entry;
    }
  };
  for (const source of theme.resolver.sets.base.sources) {
    apply(docs[source.$ref]);
  }
  for (const source of theme.resolver.modifiers?.colorMode?.contexts?.[context] ?? []) {
    apply(docs[source.$ref]);
  }
  return merged;
}

/**
 * Resolves the W3C DTCG 2025.10 gallery token documents (`resolver`, `base`,
 * `light`, `dark`) at context `context` of `colorMode`, references resolved.
 */
export function resolvedTokens(theme, context) {
  const merged = mergeContextTokens(theme, context);
  const resolve = (name, seen) => {
    const entry = merged[name];
    if (!entry) throw new Error(`gallery.resolver.json: missing token \`${name}\``);
    const raw = entry.$value;
    const target = reference(raw);
    if (target !== undefined) {
      if (seen.has(target) || !(target in merged)) {
        throw new Error(`gallery.resolver.json: \`${name}\` refers to \`${target}\`, which does not resolve`);
      }
      return resolve(target, new Set([...seen, target]));
    }
    if (typeof raw === 'object' && raw !== null && 'colorSpace' in raw) return dtcgColorToHex(raw);
    return raw;
  };
  return Object.fromEntries(Object.keys(merged).map((name) => [name, resolve(name, new Set([name]))]));
}

/** A token's value as CSS: a color as written, a number as a length in pixels (the theme's numbers are points). */
function css(name, type, value) {
  if (type === 'number') return `${value}px`;
  if (type === 'color' || type === 'fontFamily' || type === 'string') return String(value);
  throw new Error(`gallery.resolver.json: \`${name}\` is a ${type}, which the website's CSS has no form for`);
}

/** CSS variables for the canonical palette and surface finishes. */
export function galleryUiCss(theme, finishes) {
  const surfaces = Object.keys(finishes.dark);
  const properties = Object.fromEntries(surfaces.map((surface) => [
    surface,
    [...new Set([...Object.keys(finishes.dark[surface]), ...Object.keys(finishes.light[surface])])],
  ]));
  return [[':root', 'dark'], ['html.light', 'light']].map(([selector, mode]) => {
    const merged = mergeContextTokens(theme, mode);
    const values = resolvedTokens(theme, mode);
    const declarations = Object.entries(values).map(([name, value]) => `${prefix}${name}: ${css(name, merged[name].$type, value)};`);
    for (const surface of surfaces) {
      for (const property of properties[surface]) {
        const value = finishes[mode][surface][property];
        declarations.push(`${prefix}finish-${surface}-${kebab(property)}: ${value ? references(value) : 'initial'};`);
      }
    }
    return `${selector} {\n  ${declarations.join('\n  ')}\n}`;
  }).join('\n');
}
