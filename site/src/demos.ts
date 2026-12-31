import { existsSync, readFileSync } from 'node:fs';
import { publicDir } from 'astro:config/server';
import { imageMetadata } from 'astro/assets/utils';
import { asset } from './consts';

/**
 * A demo's file, by its name in `public/demos/`. The demos render apart from the
 * site (CI per build, `just site-demos` locally) and git ignores them, so a page
 * that names an absent one fails here instead of shipping a broken image.
 */
function demoFile(file: string): URL {
  const url = new URL(`demos/${file}`, publicDir);
  if (!existsSync(url))
    throw new Error(
      `public/demos/${file} is missing — run just site-demos (just gen-media --only site after a look change)`
    );
  return url;
}

/** A demo's URL. */
export function demo(file: string): string {
  demoFile(file);
  return asset(`demos/${file}`);
}

/**
 * A demo image's own size, for the box that waits for it: without one the section
 * grows as the image lands, and an in-page jump below it lands short.
 */
export async function demoSize(file: string): Promise<{ width: number; height: number }> {
  const { width, height } = await imageMetadata(readFileSync(demoFile(file)), file);
  return { width, height };
}
