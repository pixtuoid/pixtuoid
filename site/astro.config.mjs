// @ts-check
import { defineConfig } from 'astro/config';
import { readFileSync, existsSync, writeFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
import sitemap from '@astrojs/sitemap';
import { unified } from '@astrojs/markdown-remark';
import { rewriteCspMeta } from './config/csp-hashes.mjs';
import { clipFiles } from './config/clip-sources.mjs';
import rehypeCallouts from './config/rehype-callouts.mjs';
import rehypeBeautifulMermaid from './config/rehype-beautiful-mermaid.mjs';
import rehypeFigures from './config/rehype-figures.mjs';
import rehypeRepoLinks from './config/rehype-repo-links.mjs';
import { markdownPages } from './config/blog.mjs';
import features from './src/features.json' with { type: 'json' };
import showcaseData from './src/showcase.json' with { type: 'json' };
import rehypeScrollFocus from './config/rehype-scroll-focus.mjs';
import { fetchStarCount } from './config/github.mjs';
import { latestReleaseTag, resolveDisplayedVersion } from './config/released-version.mjs';
import { COMPRESS_HTML } from './config/compress-html.mjs';
import { workspacePackageField } from './config/workspace-package.mjs';

// The DISPLAYED version is the latest RELEASE tag — what `cargo install`/brew
// actually serve — not main's Cargo.toml, which runs AHEAD between a mid-cycle
// bump and its release tag; the Cargo.toml version is only the tag-less fallback.
const cargoToml = readFileSync(fileURLToPath(new URL('../Cargo.toml', import.meta.url)), 'utf8');
const { version, source: versionSource } = resolveDisplayedVersion(
  latestReleaseTag(),
  workspacePackageField(cargoToml, 'version')
);
console.log(`[pixtuoid] displayed version ${version} (from ${versionSource})`);

// Baked at build time — the CSP forbids a runtime fetch. null on any failure.
const ghStars = await fetchStarCount();

// The guards below read fields no row of the manifest holds, which its inferred type lacks.
const showcase = /** @type {any[]} */ (showcaseData);
const scDefaults = showcase.filter((c) => c.default);
if (scDefaults.length !== 1 || scDefaults[0].status !== 'live') {
  throw new Error(
    `astro.config: showcase.json needs exactly one default LIVE channel (got ${scDefaults.map((c) => c.id).join(', ') || 'none'})`
  );
}
const scIds = new Set();
/** @type {{ file: string, owner: string }[]} */
const requiredDemos = [
  { file: 'hero-poster.png', owner: 'Base.astro' },
  { file: 'hero-wide.png', owner: 'OfficeBackdrop.astro' },
  { file: 'empty.png', owner: '404.astro' },
  { file: 'space_pantry.png', owner: 'PantryFaq.astro' },
  ...['proof', 'proof-tall'].flatMap((clip) =>
    clipFiles(clip).map((file) => ({ file, owner: 'ProofSplit.astro' }))
  ),
];
for (const c of showcase) {
  if (scIds.has(c.id)) throw new Error(`astro.config: showcase.json duplicate id "${c.id}"`);
  scIds.add(c.id);
  if (c.status === 'soon') continue;
  if (c.variantsRef)
    throw new Error(
      `astro.config: showcase.json "${c.id}" has a channel-level variantsRef, retired in #468 — variant-set channels use inline "variants", live channels use variantGroups`
    );
  if (c.kind === 'clip') {
    if (!c.asset)
      throw new Error(
        `astro.config: showcase.json live clip "${c.id}" is missing the required "asset" field`
      );
    for (const file of clipFiles(c.asset))
      requiredDemos.push({ file, owner: `live clip "${c.id}"` });
    if (!Number.isFinite(c.w) || !Number.isFinite(c.h))
      throw new Error(
        `astro.config: showcase.json live clip "${c.id}" needs numeric "w"/"h" (intrinsic video dims, for CLS)`
      );
  } else if (c.kind === 'variant-set') {
    if (!(c.variants && c.variants.length))
      throw new Error(`astro.config: showcase.json variant-set "${c.id}" has no "variants"`);
    for (const v of c.variants)
      requiredDemos.push({ file: v.src, owner: `"${c.id}" variant "${v.id}"` });
  } else if (c.kind === 'live') {
    // A `live` channel is rendered by the wasm office canvas, not static demo
    // assets — no asset/w/h required, but the fallback poster IS.
    if (!c.poster)
      throw new Error(
        `astro.config: showcase.json live channel "${c.id}" needs a "poster" — the no-JS/no-wasm/reduced-motion fallback image`
      );
    requiredDemos.push({ file: c.poster, owner: `live channel "${c.id}"` });
    for (const g of c.variantGroups ?? [])
      if (g.variantsRef !== 'themes' && g.variantsRef !== 'weather')
        throw new Error(
          `astro.config: showcase.json "${c.id}" variantGroups["${g.key}"] has unknown variantsRef "${g.variantsRef}" (expected "themes" or "weather")`
        );
  } else {
    throw new Error(`astro.config: showcase.json "${c.id}" has unknown kind "${c.kind}"`);
  }
}

// Studio Wall ↔ Features bridge: showcase.json channels and the features.json
// rows carrying `channel:` must be a bijection, or the dial silently shows an
// empty accordion / a feature silently has no home.
const featureChannelOwner = new Map();
for (const f of features) {
  if (!f.channel) continue;
  if (featureChannelOwner.has(f.channel))
    throw new Error(
      `astro.config: features.json "${featureChannelOwner.get(f.channel)}" and "${f.name}" both claim channel "${f.channel}"`
    );
  featureChannelOwner.set(f.channel, f.name);
}
for (const c of showcase) {
  if (!featureChannelOwner.has(c.id))
    throw new Error(
      `astro.config: showcase.json channel "${c.id}" has no features.json row with channel:"${c.id}" — add one, or drop the channel`
    );
}
for (const [chId, name] of featureChannelOwner) {
  if (!scIds.has(chId))
    throw new Error(
      `astro.config: features.json "${name}" has channel:"${chId}" but showcase.json has no such channel — fix the id or drop channel`
    );
}

// Astro's built-in CSP (`security.csp` below) hashes the scripts it bundles
// (https://docs.astro.build/en/reference/configuration-reference/#securitycsp)
// and never adds a hash to `style-src-attr`
// (https://docs.astro.build/en/reference/configuration-reference/#securitycspstyledirectivehashes);
// this site's scripts are template-level `is:inline`, which it does not bundle
// (https://docs.astro.build/en/reference/directives-reference/#isinline). This
// hook hashes every inline script, <style> and style attribute from the BUILT html.
function cspInlineHashes() {
  return {
    name: 'csp-inline-hashes',
    hooks: {
      /** @param {{ dir: URL }} opts */
      'astro:build:done': ({ dir }) => {
        /** @type {string[]} */
        const htmlFiles = [];
        (function walk(/** @type {string} */ d) {
          for (const e of readdirSync(d, { withFileTypes: true })) {
            const p = join(d, e.name);
            if (e.isDirectory()) walk(p);
            else if (e.name.endsWith('.html')) htmlFiles.push(p);
          }
        })(fileURLToPath(dir));
        for (const file of htmlFiles) {
          const updated = rewriteCspMeta(readFileSync(file, 'utf8'));
          if (updated === null) {
            throw new Error(
              `csp-inline-hashes: no CSP <meta> found in ${file} — did security.csp get disabled?`
            );
          }
          writeFileSync(file, updated);
        }
      },
    },
  };
}

// The demos render apart from the site (CI per build, `just site-demos` locally),
// so their absence fails a build or dev server, not the config load `astro check`
// and knip share.
function demoAssets() {
  const assertRendered = () => {
    const missing = requiredDemos.filter(
      ({ file }) => !existsSync(fileURLToPath(new URL(`./public/demos/${file}`, import.meta.url)))
    );
    if (missing.length)
      throw new Error(
        `astro.config: demos missing from public/demos/: ${missing.map(({ file, owner }) => `${file} (${owner})`).join(', ')} — run just site-demos (just gen-media --only site after a look change)`
      );
  };
  return {
    name: 'demo-assets',
    hooks: { 'astro:build:start': assertRendered, 'astro:server:setup': assertRendered },
  };
}

const BASE = '/';

// The custom domain lives in the repo's Settings → Pages, not in the artifact —
// Actions deploys need no CNAME file.
export default defineConfig({
  site: workspacePackageField(cargoToml, 'homepage'),
  base: BASE,
  trailingSlash: 'always',
  compressHTML: COMPRESS_HTML,
  markdown: {
    // excludeLangs keeps ```mermaid a RAW code node — the highlighter would
    // otherwise split the source into token spans the diagram plugin cannot read
    // back (https://github.com/withastro/astro/blob/@astrojs/markdown-remark@7.4.0/packages/markdown/remark/src/index.ts#L143-L162).
    // Prism emits classes, not Shiki's inline style attributes
    // (https://docs.astro.build/en/guides/syntax-highlighting/#add-a-prism-stylesheet),
    // so it needs no CSP style hash.
    syntaxHighlight: { type: 'prism', excludeLangs: ['mermaid'] },
    // Astro 7 deprecated the legacy `markdown.rehypePlugins` key, a hard error
    // without @astrojs/markdown-remark
    // (https://github.com/withastro/astro/blob/astro@7.5.2/packages/astro/src/core/config/validate.ts#L79-L84,
    // https://github.com/withastro/astro/blob/astro@7.5.2/packages/astro/src/core/config/validate.ts#L106-L110):
    // opt back into the remark/rehype pipeline explicitly — the diagram plugin needs it.
    processor: unified({
      rehypePlugins: [
        rehypeBeautifulMermaid,
        rehypeFigures,
        rehypeScrollFocus,
        [rehypeRepoLinks, { pages: markdownPages(), base: BASE }],
        rehypeCallouts,
      ],
    }),
  },
  integrations: [sitemap(), cspInlineHashes(), demoAssets()],
  // Neither script-src nor style-src carries 'unsafe-inline': cspInlineHashes()
  // above supplies the hashes, a style attribute's under 'unsafe-hashes'.
  // 'wasm-unsafe-eval' permits WebAssembly.instantiate for the live-office hero
  // (wasm compilation ONLY, not JS eval). No frame-ancestors: a <meta> policy
  // cannot carry it, and the Pages deploy sets no response headers. NOTE:
  // security.csp is build/preview-only by design — `astro dev` serves no CSP.
  security: {
    csp: {
      directives: [
        "default-src 'self'",
        "base-uri 'self'",
        "object-src 'none'",
        "img-src 'self'",
        "media-src 'self'",
        "font-src 'self'",
        "connect-src 'self'",
        "form-action 'self'",
      ],
      scriptDirective: { resources: ["'self'", "'wasm-unsafe-eval'"] },
      styleDirective: { resources: ["'self'"] },
    },
  },
  prefetch: { prefetchAll: true, defaultStrategy: 'hover' },
  build: {
    // 'always', not the default 'auto': 'auto' inlines only sheets smaller than
    // assetsInlineLimit, pinned to 0 below, so it would inline NOTHING and every
    // page would render-block on two external CSS requests.
    inlineStylesheets: 'always',
  },
  vite: {
    define: {
      __PIXTUOID_VERSION__: JSON.stringify(version),
      __PIXTUOID_TAGLINE__: JSON.stringify(workspacePackageField(cargoToml, 'description')),
      __GH_STARS__: JSON.stringify(ghStars),
    },
    // Never inline assets as data: URLs. Vite's default inlining turned the small
    // @fontsource unicode-range subsets into data: fonts, which font-src 'self'
    // silently BLOCKED — keep the assets as files rather than adding `data:`.
    build: { assetsInlineLimit: 0 },
  },
});
