import type { APIRoute } from 'astro';
import { asset } from '../consts';

// The sitemap URL is DERIVED from the one canonical origin (`site` in
// astro.config.mjs) + BASE_URL, so a custom-domain move can't leave a stale
// hardcoded origin behind.
export const GET: APIRoute = ({ site }) => {
  const sitemap = new URL(asset('sitemap-index.xml'), site);
  return new Response(`User-agent: *\nAllow: /\n\nSitemap: ${sitemap.href}\n`, {
    headers: { 'Content-Type': 'text/plain; charset=utf-8' },
  });
};
