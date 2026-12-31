// Rendered docs and demo inputs are site build inputs, yet whether a PR runs
// that build is decided by site.yml's `scope` path list, which no build reads.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fromMarkdown } from 'mdast-util-from-markdown';
import { visit } from 'unist-util-visit';
import { BLOG_DIR, postFile, postIds } from './blog.mjs';
import { DOC_DIR } from './docs.mjs';
import docs from '../src/docs.json' with { type: 'json' };

const read = (rel) => readFileSync(new URL(rel, import.meta.url), 'utf8');

const scopePaths = () => {
  // A block scalar's indicator fails the shape assert, not the tests below.
  const scope = /id: scope\n\s+with:(?:\n\s+#.*)*\n\s+paths: ([^|>\s].*)/.exec(
    read('../../.github/workflows/site.yml')
  );
  assert.ok(scope, "site.yml's `id: scope` step has no single-line `paths:` under `with:`");
  return scope[1].split(' ');
};

// What a post shows from the repo's docs directory: an image whose path climbs out of site/ to it.
const shown = (id) => {
  const climb = '../'.repeat(BLOG_DIR.split('/').length + 1);
  const tree = fromMarkdown(readFileSync(new URL(`../${postFile(id)}`, import.meta.url), 'utf8'));
  const images = [];
  const referenced = new Set();
  visit(tree, 'image', (image) => images.push(image.url));
  visit(tree, 'imageReference', (reference) => referenced.add(reference.identifier));
  visit(tree, 'definition', (definition) => {
    if (referenced.has(definition.identifier)) images.push(definition.url);
  });
  return images
    .filter((url) => url.startsWith(`${climb}${DOC_DIR}/`))
    .map((url) => url.slice(climb.length));
};

test("site.yml's scope paths name exactly the docs the site renders and what its posts show", () => {
  const listed = scopePaths().filter((p) => p.startsWith(`${DOC_DIR}/`));
  // Equality, not a subset: a doc the site no longer renders must stop running its build.
  assert.deepEqual(
    listed.sort(),
    [...new Set([...docs.map((d) => `${DOC_DIR}/${d.file}`), ...postIds().flatMap(shown)])].sort()
  );
});

test("site.yml's scope paths name each action that builds what its pages load", () => {
  const built = [
    ...read('../../.github/workflows/site.yml').matchAll(
      /uses: \.\/(\.github\/actions\/gen-[\w-]+)/g
    ),
  ].map(([, action]) => action);
  assert.ok(built.length > 0, 'site.yml runs no `gen-` action');
  assert.deepEqual(
    built.filter((action) => !scopePaths().includes(action)),
    []
  );
});

// gen-demos' cache key is the list of what the demos are a function of, and no
// light-tier job but `check` runs gen-demos.
test("site.yml's scope paths cover every gen-demos input but the Rust workspace", () => {
  const key = /key: site-demos-\$\{\{ hashFiles\((.+)\) \}\}/.exec(
    read('../../.github/actions/gen-demos/action.yml')
  );
  assert.ok(key, "gen-demos' cache key is no single-line `site-demos-${{ hashFiles(...) }}`");
  // Beyond its web crates, site.yml's scope leaves the Rust workspace to the full tier's `check`.
  const rustWorkspace = new Set(['crates/**', 'Cargo.lock', 'Cargo.toml', 'rust-toolchain.toml']);
  const listed = scopePaths();
  // path-changed's `git diff -- <paths>` matches a directory to everything under it
  // (https://github.com/git/git/blob/effcdde351a5f37d13f21ce6d2af9c61f156cfe6/tree-walk.c#L947-L961).
  const covered = (input) => listed.some((p) => input === p || input.startsWith(`${p}/`));
  assert.deepEqual(
    [...key[1].matchAll(/'([^']+)'/g)]
      .map((m) => m[1])
      .filter((input) => !rustWorkspace.has(input) && !covered(input)),
    []
  );
});
