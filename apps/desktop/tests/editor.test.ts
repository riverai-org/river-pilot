import { describe, expect, it } from 'vitest';
import { EditorState } from '@codemirror/state';
import { ensureSyntaxTree, highlightingFor } from '@codemirror/language';
import { highlightTree } from '@lezer/highlight';
import { editorTheme, editorLanguage } from '../src/editorTheme';
import { bareFileCandidate, fileReference, inlineFileReference } from '../src/fileReference';

describe('editor languages', () => {
  it.each([
    ['README.md', '# Heading\n\nText and `inline code`.\n\n```js\nconst value = 42;\n```'],
    ['main.rs', 'fn main() { let value = "hello"; }'],
    ['main.py', 'def main():\n    return "hello"'],
    ['main.tsx', 'const value = <div>hello</div>;'],
    ['main.js', 'const value = "hello";'],
    ['main.go', 'package main\nfunc main() { println("hello") }'],
    ['main.java', 'class Main { String value = "hello"; }'],
    ['main.cpp', 'int main() { return 42; }'],
    ['main.cs', 'class Main { string value = "hello"; }'],
    ['main.swift', 'let value = "hello"'],
    ['main.kt', 'val value = "hello"'],
    ['main.dart', 'final value = "hello";'],
    ['main.rb', 'def main\n "hello"\nend'],
    ['main.sh', 'echo "hello"'],
    ['main.sql', 'SELECT 42 FROM items;'],
    ['index.html', '<div class="hello">Text</div>'],
    ['main.css', 'div { color: red; }'],
    ['config.json', '{"value": 42}'],
    ['config.yaml', 'value: true'],
    ['Cargo.toml', '[package]\nname = "hello"'],
  ])('highlights %s', async (path, doc) => {
    const language = await editorLanguage(path);
    expect(language).toBeDefined();
    const state = EditorState.create({ doc, extensions: [editorTheme, language!] });
    const tree = ensureSyntaxTree(state, doc.length, 100)!;
    const tokens: string[] = [];
    highlightTree(tree, { style: (tags) => highlightingFor(state, tags) }, (from, to) =>
      tokens.push(doc.slice(from, to)),
    );
    expect(tokens.length).toBeGreaterThan(0);
    if (path.endsWith('.md')) {
      expect(tokens.map((token) => token.trim())).toContain('Heading');
      expect(tree.resolveInner(doc.indexOf('inline code')).name).toBe('InlineCode');
    }
  });
  it('uses the shared keyword and function classes for Rust declarations and method calls', async () => {
    const doc = 'pub fn attention(value: &mut Graph) { value.finish(); }';
    const language = await editorLanguage('main.rs');
    const state = EditorState.create({ doc, extensions: [editorTheme, language!] });
    const tokens = new Map<string, string>();
    highlightTree(
      ensureSyntaxTree(state, doc.length, 100)!,
      { style: (tags) => highlightingFor(state, tags) },
      (from, to, className) => tokens.set(doc.slice(from, to), className),
    );
    expect(tokens.get('pub')).toBe('tok-keyword');
    expect(tokens.get('fn')).toBe('tok-keyword');
    expect(tokens.get('mut')).toBe('tok-keyword');
    expect(tokens.get('attention')).toBe('tok-function');
    expect(tokens.get('finish')).toBe('tok-function');
    expect(tokens.has('value')).toBe(false);
    expect(tokens.has('Graph')).toBe(false);
  });
  it('leaves unknown extensions as plain text', () =>
    expect(editorLanguage('file.unknown')).toBeUndefined());
});

describe('file references', () => {
  it.each([
    ['src/main.rs#L12', { path: 'src/main.rs', location: { line: 12, column: 1 } }],
    ['/tmp/main.rs:12:4', { path: '/tmp/main.rs', location: { line: 12, column: 4 } }],
    [
      'file:///tmp/hello%20world.md#L3C2',
      { path: '/tmp/hello world.md', location: { line: 3, column: 2 } },
    ],
    ['README.md#notes', { path: 'README.md' }],
    ['src/main.rs#L12-L20', { path: 'src/main.rs', location: { line: 12, column: 1 } }],
    ['main.rs:12:3', { path: 'main.rs', location: { line: 12, column: 3 } }],
    ['Makefile:7', { path: 'Makefile', location: { line: 7, column: 1 } }],
    [
      'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png',
      { path: 'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png' },
    ],
    [
      'C:%5CUsers%5Cada%5CAppData%5CLocal%5CTemp%5Crp-win-real-menu.png',
      { path: 'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png' },
    ],
    [
      'C:/Users/ada/AppData/Local/Temp/rp-win-real-menu.png',
      { path: 'C:/Users/ada/AppData/Local/Temp/rp-win-real-menu.png' },
    ],
    [
      'C:\\Users\\ada\\src\\main.rs:12:4',
      { path: 'C:\\Users\\ada\\src\\main.rs', location: { line: 12, column: 4 } },
    ],
    [
      'C:\\Users\\ada\\src\\main.rs#L12C4',
      { path: 'C:\\Users\\ada\\src\\main.rs', location: { line: 12, column: 4 } },
    ],
    [
      'file:///C:/Users/My%20User/shot.png#L3C2',
      { path: 'C:/Users/My User/shot.png', location: { line: 3, column: 2 } },
    ],
    ['file://localhost/C:/Users/ada/shot.png', { path: 'C:/Users/ada/shot.png' }],
  ])('parses %s', (text, expected) => expect(fileReference(text)).toEqual(expected));
  it.each([
    'https://example.com',
    'mailto:me@example.com',
    'javascript:alert(1)',
    '#heading',
    'file://remote/tmp/a',
    'file://remote/C:/a.png',
    'file://%',
    'src/%invalid.rs',
    'c:relative.png',
    'arXiv:2510.13786',
    'arXiv:2510.13786v2',
    'arXiv:hep-th/9901001',
    'doi:10.1000/182',
    'doi:10.48550/arXiv.2510.13786',
    'urn:isbn:0451450523',
  ])('does not open %s as a local file', (text) => expect(fileReference(text)).toBeUndefined());
  it('detects path-shaped inline code without linking bare identifiers, versions, domains, or commands', () => {
    for (const text of [
      'src/main.rs',
      './some-file',
      '/tmp/test.md:12',
      '日本語/設定.json',
      'README.md:1',
      'docs/notes.v2',
      'media/clip.mp3',
      'dist/archive.7z',
      'media/clip.3g2',
      'assets/clip.3gp2',
      'logs/20261203.log',
      'docs/2026.12.03-notes.md',
      'Makefile:7',
      'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png',
      'C:/Users/ada/AppData/Local/Temp/rp-win-real-menu.png',
    ])
      expect(inlineFileReference(text)).toBe(true);
    for (const text of [
      'value',
      'fn main()',
      'npm run build',
      'https://example.com',
      'fix/admin-rollout-replica-moves',
      'team/feature/subtask',
      '組/機能',
      // Bare basenames without a path or :line stay plain unless matched in the workspace index.
      'README.md',
      'process.env',
      'React.memo',
      'item.id',
      '1.2.3',
      'v1.2.3',
      '3.14',
      '10.0.0.1',
      '2510.13786',
      '2510.13786v2',
      'arXiv:2510.13786',
      'doi:10.1000/182',
      'doi:10.48550/arXiv.2510.13786',
      'papers/2510.13786',
      'papers/2510.13786v2',
      'releases/1.2.3',
      'releases/v1.2.3',
      'example.com',
      'localhost:3000/index.html',
      'api.acme.ai:8080',
    ])
      expect(inlineFileReference(text)).toBe(false);
    for (const text of [
      'notes.v2',
      'clip.mp3',
      'archive.7z',
      'clip.3g2',
      '20261203.log',
      '2026.12.03-notes.md',
    ])
      expect(bareFileCandidate(text)).toBe(true);
    for (const text of [
      '2510.13786',
      '2510.13786v2',
      'arXiv:2510.13786',
      '3.14',
      'v1.2.3',
      '10.0.0.1',
      'syslog.1',
    ])
      expect(bareFileCandidate(text)).toBe(false);
  });
  it.each([
    '34.182.168.14',
    '127.0.0.1',
    '0.0.0.0',
    '255.255.255.255',
    '192.168.001.010',
    '::1',
    '::',
    '2001:db8::1',
    'fe80::1',
    '2001:0db8:85a3:0000:0000:8a2e:0370:7334',
    '::ffff:192.168.0.1',
    '[2001:db8::1]',
    '[::1]',
    '10.0.0.1:8080',
    '34.182.168.14:22',
    '[::1]:443',
    '[2001:db8::1]:8080',
    '0.0.0.0/0',
    '10.0.0.0/8',
    '192.168.1.0/24',
    '2001:db8::/32',
    '::/0',
    'fe80::/10',
  ])('leaves IP address %s plain, not a file link', (text) =>
    expect(inlineFileReference(text)).toBe(false),
  );
  /** A name of `length` characters, of labels of at most 63, that ends in `.internal`. */
  const internalName = (length: number) =>
    `${['a', 'b', 'c'].map((c) => c.repeat(63)).join('.')}.${'d'.repeat(length - 201)}.internal`;
  it.each([
    // The two hosts River Pilot once tried to open as files, their private labels renamed.
    'viewer.acme-amd-api.mad.internal:8000',
    'admin-build-rust.tail1b2c3d.ts.net:443',
    'api.example.com:443',
    'foo.svc.cluster.local:8080',
    'db.lan:5432',
    'printer.local:631',
    // A suffix only hosts carry takes any port.
    'nas.home.arpa:5000',
    'app.localhost:3000',
    'host.localdomain:22',
    'my-app.cloud:80',
    'kube-dns.kube-system.svc.cluster.local:53',
    'machine.tail1b2c3d.ts.net:22',
    'x.internal:1',
    'x.internal:65535',
    `${'a'.repeat(63)}.internal:80`,
    `${internalName(253)}:80`,
    // A suffix files share too takes a port of 100 or more.
    'redis.default.svc:6379',
    'api.example.dev:8443',
    'example.com:443',
    'printer.local:100',
    // The accepted loss: a lowercase file with such a suffix, cited at line 100 or later.
    'jail.local:120',
    'localhost:3000',
    'localhost:1',
  ])('leaves host with port %s plain, not a file link', (text) =>
    expect(inlineFileReference(text)).toBe(false),
  );
  it.each([
    // A file at a line, whose extension is also a top-level domain.
    'foo.rs:12',
    'x.rs:12',
    'notes.md:3',
    'run.sh:7',
    'app.py:10',
    'index.ts:5',
    'main.go:9',
    'script.pl:4',
    'logo.ai:1',
    'chat.io:2',
    'todo.org:42',
    'config.example:3',
    'parse.test:12',
    // A file at a line with several dots.
    'config.prod.yaml:3',
    'Makefile:12',
    'main.rs:42',
    'src/main.rs:42',
    './a.b.c:3',
    '~/x.y:1',
    // A suffix files share too, with a number below 100, is a file at a line.
    'jail.local:12',
    'fail2ban.local:3',
    'rc.local:7',
    'config.json.local:5',
    'webpack.config.dev:7',
    'service.svc:20',
    'circuit.net:12',
    'input.com:7',
    'x.com:12',
    'printer.local:99',
    // A capital, a lead, a folder or a second number makes a host's suffix a file's name.
    'Makefile.local:120',
    'Dockerfile.dev:345',
    'Service1.svc:200',
    'Notes.internal:3',
    '.env.local:300',
    'config/db.local:500',
    './printer.local:631',
    './localhost:3000',
    './jail.local:120',
    'api.example.com:443:1',
    // A single word with a port is a file at a line, unless it is `localhost`.
    'local:12',
    'dev:3',
    'internal:8080',
    // A name that breaks the DNS grammar, or a number that is no port, is no host with a port.
    'snake_case.internal:80',
    '-x.internal:80',
    'x-.internal:80',
    'a..internal:80',
    `${'a'.repeat(64)}.internal:80`,
    `${internalName(254)}:80`,
    'x.internal:0',
    'x.internal:08',
    'x.internal:65536',
  ])('still links file at a line %s', (text) => expect(inlineFileReference(text)).toBe(true));
  it.each([
    'foo/bar.rs',
    'src/main.rs:42',
    'main.rs:42',
    'Makefile:12',
    '~/notes/todo.md',
    '~/.config',
    '/etc/hosts',
    '/var/log/syslog.1',
    './scripts',
    '../README.md',
    './releases/1.2.3',
    // A group that is not hex, or too few groups, is no IPv6 address.
    'beef:1:2',
    'face:42',
  ])('still links path %s', (text) => expect(inlineFileReference(text)).toBe(true));
});
