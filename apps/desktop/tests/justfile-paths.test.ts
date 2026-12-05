// The root justfile runs the desktop's scripts from the repository root, so
// every script a recipe runs with node, or imports, names its path from there.
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, it } from 'vitest';

const root = join(__dirname, '..', '..', '..');

it('runs only scripts that exist from the repository root', () => {
  const justfile = readFileSync(join(root, 'justfile'), 'utf8');
  const scripts = [
    ...justfile.matchAll(/\bnode (?:-e .*?import\("\.\/)?([\w./-]+\.m?js)\b/g),
    ...justfile.matchAll(/import\("\.\/([\w./-]+\.m?js)"\)/g),
  ].map((match) => match[1]);
  expect(scripts).toContain('apps/desktop/scripts/cargo-app.mjs');
  expect(scripts.filter((script) => !existsSync(join(root, script)))).toEqual([]);
});
