import { existsSync } from 'node:fs';
import { publicDir } from 'astro:config/server';
import { asset } from './consts';

/**
 * A demo's URL, by its name in `public/demos/`. The demos render apart from the
 * site (CI per build, `just site-demos` locally) and git ignores them, so a page
 * that names an absent one fails here instead of shipping a broken image.
 */
export function demo(file: string): string {
  const path = `demos/${file}`;
  if (!existsSync(new URL(path, publicDir)))
    throw new Error(
      `public/${path} is missing — run just site-demos (just gen-media --only site after a look change)`
    );
  return asset(path);
}
