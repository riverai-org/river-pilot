import { existsSync, globSync, readFileSync, statSync } from 'node:fs';
import { dirname, extname, relative, resolve } from 'node:path';
import vm from 'node:vm';
import ts from 'typescript';
import { build, type Rollup } from 'vite';
import { describe, expect, it } from 'vitest';

const DESKTOP_ROOT = resolve(import.meta.dirname, '..');
const SRC_ROOT = resolve(DESKTOP_ROOT, 'src');

const FORBIDDEN_EXTENSIONS = new Set(['.css', '.scss', '.sass', '.less', '.tsx', '.jsx']);
const FORBIDDEN_PACKAGES = [/^react(?:\/|$)/, /^react-dom(?:\/|$)/, /^@tauri-apps(?:\/|$)/];
const FORBIDDEN_DOM_GLOBALS = new Set([
  'document',
  'window',
  'localStorage',
  'sessionStorage',
  'HTMLElement',
  'HTMLDetailsElement',
  'Element',
  'Node',
  'Range',
  'Highlight',
  'CSS',
  'getComputedStyle',
]);
const RESOLVE_EXTENSIONS = ['.ts', '.tsx', '.mts', '.mjs', '.js', '.jsx', '.json', '.css'];

function isTypeOnlyNamed(elements: readonly (ts.ImportSpecifier | ts.ExportSpecifier)[]): boolean {
  return elements.length > 0 && elements.every((element) => element.isTypeOnly);
}

/** Runtime module specifiers imported or re-exported by `filePath` (excluding type-only edges). */
function runtimeSpecifiers(filePath: string): string[] {
  const text = readFileSync(filePath, 'utf8');
  const kind = filePath.endsWith('.tsx')
    ? ts.ScriptKind.TSX
    : filePath.endsWith('.jsx')
      ? ts.ScriptKind.JSX
      : ts.ScriptKind.TS;
  const sourceFile = ts.createSourceFile(filePath, text, ts.ScriptTarget.Latest, false, kind);
  const specifiers: string[] = [];

  const visit = (node: ts.Node) => {
    if (ts.isImportDeclaration(node) && ts.isStringLiteral(node.moduleSpecifier)) {
      const clause = node.importClause;
      const typeOnly =
        clause?.isTypeOnly ||
        (!clause?.name &&
          clause?.namedBindings &&
          ts.isNamedImports(clause.namedBindings) &&
          isTypeOnlyNamed(clause.namedBindings.elements));
      if (!typeOnly) specifiers.push(node.moduleSpecifier.text);
    } else if (
      ts.isExportDeclaration(node) &&
      node.moduleSpecifier &&
      ts.isStringLiteral(node.moduleSpecifier)
    ) {
      const typeOnly =
        node.isTypeOnly ||
        (node.exportClause &&
          ts.isNamedExports(node.exportClause) &&
          isTypeOnlyNamed(node.exportClause.elements));
      if (!typeOnly) specifiers.push(node.moduleSpecifier.text);
    } else if (
      ts.isCallExpression(node) &&
      node.arguments.length === 1 &&
      ts.isStringLiteral(node.arguments[0]) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) && node.expression.text === 'require'))
    ) {
      specifiers.push(node.arguments[0].text);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return specifiers;
}

function resolveLocalModule(fromFile: string, specifier: string): string | undefined {
  const clean = specifier.split(/[?#]/, 1)[0];
  const base = resolve(dirname(fromFile), clean);
  if (existsSync(base) && statSync(base).isFile()) return base;
  for (const ext of RESOLVE_EXTENSIONS) {
    const candidate = `${base}${ext}`;
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  for (const ext of RESOLVE_EXTENSIONS) {
    const candidate = resolve(base, `index${ext}`);
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return undefined;
}

function auditImportGraph(entryFile: string): string[] {
  const violations: string[] = [];
  const visited = new Set<string>();

  const walk = (filePath: string, chain: string[]) => {
    if (visited.has(filePath)) return;
    visited.add(filePath);
    const ext = extname(filePath);
    if (FORBIDDEN_EXTENSIONS.has(ext)) {
      violations.push(`Forbidden worker dependency (${ext}): ${chain.join(' -> ')}`);
      return;
    }
    for (const specifier of runtimeSpecifiers(filePath)) {
      const clean = specifier.split(/[?#]/, 1)[0];
      if (clean.startsWith('.') || clean.startsWith('/')) {
        const target = resolveLocalModule(filePath, specifier);
        if (!target) {
          violations.push(`Unresolved worker import "${specifier}" from ${chain.join(' -> ')}`);
          continue;
        }
        walk(target, [...chain, relative(DESKTOP_ROOT, target)]);
      } else if (FORBIDDEN_PACKAGES.some((pattern) => pattern.test(clean))) {
        violations.push(
          `Forbidden worker package "${specifier}": ${chain.join(' -> ')} -> ${specifier}`,
        );
      }
    }
  };

  walk(entryFile, [relative(DESKTOP_ROOT, entryFile)]);
  return violations;
}

/** Finds non-property, non-declaration identifier references to browser DOM globals in a bundle. */
function findDomGlobalReferences(code: string, filename: string): string[] {
  const sourceFile = ts.createSourceFile(
    filename,
    code,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.JS,
  );
  const hits: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isIdentifier(node) && FORBIDDEN_DOM_GLOBALS.has(node.text)) {
      const parent = node.parent;
      const nonReference =
        (ts.isPropertyAccessExpression(parent) && parent.name === node) ||
        (ts.isPropertyAssignment(parent) && parent.name === node) ||
        (ts.isMethodDeclaration(parent) && parent.name === node) ||
        (ts.isBindingElement(parent) && parent.propertyName === node) ||
        (ts.isLabeledStatement(parent) && parent.label === node) ||
        (ts.isParameter(parent) && parent.name === node) ||
        (ts.isVariableDeclaration(parent) && parent.name === node) ||
        (ts.isFunctionDeclaration(parent) && parent.name === node) ||
        (ts.isClassDeclaration(parent) && parent.name === node) ||
        (ts.isPropertyDeclaration(parent) && parent.name === node) ||
        (ts.isGetAccessorDeclaration(parent) && parent.name === node) ||
        (ts.isSetAccessorDeclaration(parent) && parent.name === node);
      if (!nonReference) hits.push(node.text);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return [...new Set(hits)];
}

async function bundleWorker(entryFile: string): Promise<string> {
  const previousNodeEnv = process.env.NODE_ENV;
  process.env.NODE_ENV = 'production';
  let result: Awaited<ReturnType<typeof build>>;
  try {
    result = await build({
      root: DESKTOP_ROOT,
      configFile: resolve(DESKTOP_ROOT, 'vite.config.ts'),
      mode: 'production',
      logLevel: 'silent',
      build: {
        write: false,
        sourcemap: false,
        assetsInlineLimit: 0,
        rolldownOptions: {
          input: entryFile,
          output: {
            format: 'iife',
            codeSplitting: false,
          },
        },
      },
    });
  } finally {
    if (previousNodeEnv === undefined) delete process.env.NODE_ENV;
    else process.env.NODE_ENV = previousNodeEnv;
  }
  const outputs = Array.isArray(result) ? result : [result];
  const entries = outputs
    .filter((item): item is Rollup.RollupOutput => 'output' in item)
    .flatMap((item) => item.output);
  const cssAssets = entries.filter(
    (item): item is Rollup.OutputAsset => item.type === 'asset' && item.fileName.endsWith('.css'),
  );
  expect(cssAssets).toEqual([]);
  const chunks = entries.filter((item): item is Rollup.OutputChunk => item.type === 'chunk');
  expect(chunks).toHaveLength(1);
  return chunks[0].code;
}

function runWorkerInSandbox(code: string, filename: string, messages: unknown[]): unknown[] {
  const posted: unknown[] = [];
  const scope: Record<string, unknown> = {
    postMessage: (message: unknown) => {
      posted.push(message);
    },
    onmessage: null,
    console,
    URL,
    URLSearchParams,
    TextEncoder,
    TextDecoder,
    setTimeout,
    clearTimeout,
    queueMicrotask,
    structuredClone,
    AbortController,
    AbortSignal,
    atob,
    btoa,
    crypto,
    performance,
  };
  scope.self = scope;
  scope.globalThis = scope;
  const context = vm.createContext(scope);
  vm.runInContext(code, context, { filename });
  const onmessage = scope.onmessage as ((event: { data: unknown }) => void) | null;
  expect(typeof onmessage).toBe('function');
  for (const data of messages) {
    onmessage!({ data });
  }
  return posted;
}

const WORKER_ENTRIES = globSync('**/*.worker.{ts,tsx,js,mjs}', { cwd: SRC_ROOT })
  .sort()
  .map((file) => resolve(SRC_ROOT, file));

describe('Web Worker bundle safety', () => {
  it('discovers all desktop worker entrypoints', () => {
    expect(WORKER_ENTRIES.map((file) => relative(SRC_ROOT, file))).toEqual([
      'fileSearch.worker.ts',
      'findInChat.worker.ts',
      'markdown.worker.ts',
    ]);
  });

  it('never transitively imports CSS, JSX/TSX UI components, React, or Tauri into any worker or markdownTree', () => {
    const entries = [...WORKER_ENTRIES, resolve(SRC_ROOT, 'markdownTree.ts')];
    const violations = entries.flatMap((entry) => auditImportGraph(entry));
    expect(violations).toEqual([]);
  });

  it('bundles and executes every worker in a DOM-free worker sandbox without document or window', async () => {
    const markdownCode = await bundleWorker(resolve(SRC_ROOT, 'markdown.worker.ts'));
    expect(findDomGlobalReferences(markdownCode, 'markdown.worker.js')).toEqual([]);
    const markdownResults = runWorkerInSandbox(markdownCode, 'markdown.worker.js', [
      [
        '# Plan &amp; Notes &mdash; &#x2713;',
        '',
        '- [x] Done',
        '- [/] Active',
        '- [ ] Next',
        '',
        'See 655030ad, [link](plan:655030ad-1111-4222-8333-444455556666), www.example.com, https://[::1]:3000/ok, $x^2$, and 18:53 UTC.',
      ].join('\n'),
    ]);
    expect(markdownResults).toHaveLength(1);
    const parsed = markdownResults[0] as {
      tree?: { type: string; children: unknown[] };
      error?: string;
    };
    expect(parsed.error).toBeUndefined();
    expect(parsed.tree?.type).toBe('root');
    const serialized = JSON.stringify(parsed.tree);
    expect(serialized).toContain('Plan & Notes — ✓');
    expect(serialized).toContain('"href":"plan:655030ad"');
    expect(serialized).toContain('"href":"plan:655030ad-1111-4222-8333-444455556666"');
    expect(serialized).toContain('"href":"https://www.example.com"');
    expect(serialized).toContain('"href":"https://[::1]:3000/ok"');
    expect(serialized).toContain('"dataState":"in_progress"');
    expect(serialized).toContain('"tagName":"time"');

    const fileSearchCode = await bundleWorker(resolve(SRC_ROOT, 'fileSearch.worker.ts'));
    expect(findDomGlobalReferences(fileSearchCode, 'fileSearch.worker.js')).toEqual([]);
    const fileSearchResults = runWorkerInSandbox(fileSearchCode, 'fileSearch.worker.js', [
      { paths: ['src/markdownTree.ts', 'src/planIds.ts'] },
      { query: 'plan' },
    ]);
    expect(fileSearchResults).toEqual([
      {
        query: 'plan',
        results: [expect.objectContaining({ path: 'src/planIds.ts' })],
      },
    ]);

    const findCode = await bundleWorker(resolve(SRC_ROOT, 'findInChat.worker.ts'));
    expect(findDomGlobalReferences(findCode, 'findInChat.worker.js')).toEqual([]);
    const findResults = runWorkerInSandbox(findCode, 'findInChat.worker.js', [
      {
        id: 1,
        source: 'hello',
        flags: 'gi',
        keys: [1],
        texts: [[1, 'say hello world']],
        known: [null],
      },
    ]);
    expect(findResults).toEqual([
      {
        id: 1,
        found: [{ offsets: [4, 9], more: false }],
      },
    ]);
  });
});
