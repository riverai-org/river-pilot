import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { ALLOWED, EXCEPTIONS, check } from '../scripts/check-licenses.mjs';

const SCRIPT = fileURLToPath(new URL('../scripts/check-licenses.mjs', import.meta.url));

type Listing = Record<string, { name: string; versions: string[] }[]>;

/** A listing shaped like today's: permissive packages and every exception. */
function listing(): Listing {
  return {
    MIT: [
      { name: 'react', versions: ['19.2.0'] },
      { name: 'mermaid', versions: ['12.1.0'] },
    ],
    ISC: [{ name: 'semver', versions: ['7.7.3'] }],
    'MIT OR Apache-2.0': [{ name: '@tauri-apps/plugin-opener', versions: ['2.7.0'] }],
    '(MPL-2.0 OR Apache-2.0)': [{ name: 'dompurify', versions: ['3.4.17'] }],
    'EPL-2.0': [{ name: 'elkjs', versions: ['0.9.3'] }],
    Unknown: [{ name: 'khroma', versions: ['2.1.0'] }],
  };
}

function run(input: string) {
  return spawnSync(process.execPath, [SCRIPT], { input, encoding: 'utf8' });
}

describe('the desktop npm license check', () => {
  it('passes permissive licenses and the named exceptions', () => {
    expect(check(listing())).toEqual({ packages: 7, problems: [] });
  });

  it('fails a package under a license that is not on the list', () => {
    const packages = listing();
    packages['GPL-3.0-only'] = [{ name: 'copyleft', versions: ['1.0.0'] }];
    packages['MIT AND GPL-3.0-only'] = [{ name: 'mixed', versions: ['2.0.0'] }];
    expect(check(packages).problems).toEqual([
      'copyleft@1.0.0 is licensed GPL-3.0-only, which is not on the list in scripts/check-licenses.mjs',
      'mixed@2.0.0 is licensed MIT AND GPL-3.0-only, which is not on the list in scripts/check-licenses.mjs',
    ]);
  });

  it('fails a package with no license field unless it is excepted', () => {
    const packages = listing();
    packages.Unknown.push({ name: 'unlabelled', versions: ['0.1.0'] });
    expect(check(packages).problems).toEqual([
      'unlabelled@0.1.0 is licensed Unknown, which is not on the list in scripts/check-licenses.mjs',
    ]);
  });

  it('holds an exception to the versions it names', () => {
    const packages = listing();
    packages['EPL-2.0'] = [{ name: 'elkjs', versions: ['0.9.3', '0.10.0'] }];
    expect(check(packages).problems).toEqual([
      'elkjs@0.9.3, 0.10.0 is licensed EPL-2.0, which is not on the list in scripts/check-licenses.mjs',
      'The exception for elkjs@0.9.3 (EPL-2.0) matches no package; remove it',
    ]);
  });

  it('holds an exception to the license it names', () => {
    const packages = listing();
    delete packages['(MPL-2.0 OR Apache-2.0)'];
    packages['MPL-2.0'] = [{ name: 'dompurify', versions: ['3.5.0'] }];
    expect(check(packages).problems).toEqual([
      'dompurify@3.5.0 is licensed MPL-2.0, which is not on the list in scripts/check-licenses.mjs',
      'The exception for dompurify ((MPL-2.0 OR Apache-2.0)) matches no package; remove it',
    ]);
  });

  it('fails an exception no package uses', () => {
    const packages = listing();
    delete packages.Unknown;
    expect(check(packages).problems).toEqual([
      'The exception for khroma@2.1.0 (Unknown) matches no package; remove it',
    ]);
  });

  it('lists no exception for a license the list allows', () => {
    for (const exception of EXCEPTIONS) expect(ALLOWED.has(exception.license)).toBe(false);
  });

  it('exits non-zero and names the package from the command line', () => {
    const packages = listing();
    packages['AGPL-3.0-only'] = [{ name: 'network-copyleft', versions: ['3.0.0'] }];
    const failed = run(JSON.stringify(packages));
    expect(failed.status).toBe(1);
    expect(failed.stderr).toContain('network-copyleft@3.0.0 is licensed AGPL-3.0-only');

    const passed = run(JSON.stringify(listing()));
    expect(passed.stderr).toBe('');
    expect(passed.status).toBe(0);
    expect(passed.stdout).toContain('7 production packages, every license allowed');
  });

  it('fails an empty listing, which means nothing was installed', () => {
    const empty = run('{}');
    expect(empty.status).toBe(1);
    expect(empty.stderr).toContain('The listing holds no packages');
  });
});
