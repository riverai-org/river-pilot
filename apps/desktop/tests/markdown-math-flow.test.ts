import { expect, it } from 'vitest';
import { unified } from 'unified';
import remarkParse from 'remark-parse';
import { visit } from 'unist-util-visit';
import { mathPlugins } from '../src/mathPlugins';
import remarkMath from 'remark-math';
import type { Root } from 'mdast';

const processor = unified().use(remarkParse).use(mathPlugins);
const baseline = unified().use(remarkParse).use(remarkMath, { singleDollarTextMath: false });

it.each([
  'Before.\n\\[\nafter',
  'Before.\n\\[\nafter\n---',
  'Before.\n\\[\n\nafter',
  'Before.\n\\[\n- x',
  '> Before.\n> \\[\n> after\n\nOutside \\]',
  '> Before.\n> \\[\n> - x\n\nOutside \\]',
  '- Before.\n  \\[\n  - x\n\nOutside \\]',
  '> Before.\n> \\[\n> - x\n\n> Before.\n> \\[\n> - y\n\nOutside \\]',
  'Before.\n\\[\n\t- x\n\nOutside **text**.',
])('ends unfinished bracket blocks like dollar fences: %s', (source) => {
  const dollars = source.replaceAll('\\[', () => '$$');
  expect(processor.runSync(processor.parse(source), source)).toEqual(
    baseline.runSync(baseline.parse(dollars), dollars),
  );
});
function parse(source: string) {
  const tree = processor.runSync(processor.parse(source), source) as Root;
  const math: string[] = [];
  visit(tree, 'math', (node) => {
    math.push(node.value);
  });
  return { tree, math };
}

it.each(['- x + y', '> x + y', '# x + y', '- x + y\n\n> z + w', '```text\n- x + y\n```'])(
  'parses standalone bracket fences as math before Markdown blocks: %s',
  (source) => {
    const { tree, math } = parse(`Before.\n\\[\n${source}\n\\]\nAfter.`);
    expect(math).toEqual([source]);
    expect(tree.children.map((node) => node.type)).toEqual(['paragraph', 'math', 'paragraph']);
  },
);

it.each([
  ['root', '\\[\n- x + y\n\\]'],
  ['indented', '  \\[\n  - x + y\n  \\]'],
  ['blockquote', '> \\[\n> - x + y\n> \\]'],
  ['list', '- \\[\n  - x + y\n  \\]'],
  ['CRLF', '\\[\r\n- x + y\r\n\\]'],
])('honors %s container boundaries and indentation', (_, source) => {
  const { tree, math } = parse(`${source}\n\nAfter **math**.`);
  expect(math).toEqual(['- x + y']);
  expect(tree.children.at(-1)).toMatchObject({ type: 'paragraph' });
  const strong: string[] = [];
  visit(tree, 'strong', (node) => {
    strong.push(String(node.children[0].type));
  });
  expect(strong).toEqual(['text']);
});

it.each([
  '> \\[\n> - x + y\n\nOutside \\]\n\nAfter **math**.',
  '- \\[\n  - x + y\n\nOutside \\]\n\nAfter **math**.',
])(
  'ends unfinished math at its container boundary without consuming outside Markdown',
  (source) => {
    const { tree, math } = parse(source);
    expect(math).toEqual(['- x + y']);
    const strong: string[] = [];
    visit(tree, 'strong', (node) => {
      strong.push(String(node.children[0].type));
    });
    expect(strong).toEqual(['text']);
  },
);

it('parses a streamed block consistently as its closing fence arrives', () => {
  for (const ending of ['', '\n', '\n\\]', '\n\\]\nAfter.']) {
    const { tree, math } = parse(`Before.\n\\[\n- x + y${ending}`);
    expect(math).toEqual(['- x + y']);
    expect(tree.children.map((node) => node.type)).toEqual(
      ending.endsWith('After.') ? ['paragraph', 'math', 'paragraph'] : ['paragraph', 'math'],
    );
  }
});

it('handles empty unfinished fences and cloned processors without shared parse state', () => {
  processor.parse('Freeze the processor.');
  const clone = processor();
  for (const parser of [processor, clone]) {
    for (const source of ['\\[', '\\[\n', '\\[\n- x', 'Before.\n\\[\nafter\n---']) {
      const dollars = source.replaceAll('\\[', () => '$$');
      expect(parser.runSync(parser.parse(source), source)).toEqual(
        baseline.runSync(baseline.parse(dollars), dollars),
      );
    }
  }
});
