// The licenses the desktop app's production npm packages may use. The app
// bundles these packages, so each license must let it ship them under
// Apache-2.0. Reads `pnpm licenses list --prod --json` on stdin:
//
//   pnpm licenses list --prod --json | node scripts/check-licenses.mjs
//
// and fails, naming the package, on a license that is not on the list. A new
// license needs a review before it joins the list; a package that cannot use
// the list needs a named exception below.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

/** SPDX expressions, exactly as pnpm reports them, that any package may use. */
export const ALLOWED = new Set([
  '0BSD',
  'Apache-2.0',
  'Apache-2.0 OR MIT',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'CC0-1.0',
  'ISC',
  'MIT',
  'MIT OR Apache-2.0',
  'MIT-0',
  'Unlicense',
  'Zlib',
]);

/**
 * Packages allowed a license that is not on the list, each for the reason
 * given. An exception holds only for the license it names and, when it names
 * versions, only for those: a new version needs its license checked again.
 * An exception that no package uses fails the check, so the list stays true.
 */
export const EXCEPTIONS = [
  {
    // Dual-licensed; the app takes it under Apache-2.0. NOTICE names it.
    name: 'dompurify',
    license: '(MPL-2.0 OR Apache-2.0)',
  },
  {
    // Mermaid's graph layout engine, which the app bundles unmodified through
    // Mermaid. EPL-2.0 is weak copyleft at file level, like MPL-2.0: its
    // source stays available upstream. NOTICE names it.
    name: 'elkjs',
    versions: ['0.9.3'],
    license: 'EPL-2.0',
  },
  {
    // Mermaid's colour library. Its package.json has no license field, so
    // pnpm reports Unknown; the license file it ships is MIT.
    name: 'khroma',
    versions: ['2.1.0'],
    license: 'Unknown',
  },
];

/**
 * Every problem with a `pnpm licenses list --json` listing: a package under
 * a license that is neither allowed nor excepted, or an unused exception.
 */
export function check(listing, { allowed = ALLOWED, exceptions = EXCEPTIONS } = {}) {
  const problems = [];
  const used = new Set();
  let packages = 0;
  for (const [license, entries] of Object.entries(listing)) {
    for (const { name, versions } of entries) {
      packages++;
      if (allowed.has(license)) continue;
      const exception = exceptions.find(
        (candidate) =>
          candidate.name === name &&
          candidate.license === license &&
          (!candidate.versions ||
            versions.every((version) => candidate.versions.includes(version))),
      );
      if (exception) {
        used.add(exception);
        continue;
      }
      problems.push(
        `${name}@${versions.join(', ')} is licensed ${license}, which is not on the list in scripts/check-licenses.mjs`,
      );
    }
  }
  for (const exception of exceptions) {
    if (!used.has(exception)) {
      const versions = exception.versions ? `@${exception.versions.join(', ')}` : '';
      problems.push(
        `The exception for ${exception.name}${versions} (${exception.license}) matches no package; remove it`,
      );
    }
  }
  return { packages, problems };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { packages, problems } = check(JSON.parse(readFileSync(0, 'utf8')));
  if (packages === 0) {
    console.error('The listing holds no packages; run pnpm install first');
    process.exit(1);
  }
  if (problems.length) {
    for (const problem of problems) console.error(problem);
    process.exit(1);
  }
  console.log(`${packages} production packages, every license allowed`);
}
