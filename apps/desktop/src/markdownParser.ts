import type { Root } from 'hast';

let worker: Worker | undefined;
let pending: Promise<unknown> = Promise.resolve();
const cache = new Map<string, Root>();

export function cachedDocumentMarkdown(text: string): Root | undefined {
  const tree = cache.get(text);
  if (tree) {
    cache.delete(text);
    cache.set(text, tree);
  }
  return tree;
}

export function parseDocumentMarkdown(
  text: string,
  active: () => boolean,
): Promise<Root | undefined> {
  const result = pending.then(() => {
    if (!active()) return;
    const cached = cachedDocumentMarkdown(text);
    if (cached) return cached;
    const parser = (worker ??= new Worker(new URL('./markdown.worker.ts', import.meta.url), {
      type: 'module',
      name: 'document-markdown',
    }));
    return new Promise<Root>((resolve, reject) => {
      const fail = (message: string) => {
        clearTimeout(deadline);
        parser.terminate();
        worker = undefined;
        reject(new Error(message));
      };
      const deadline = setTimeout(
        () => fail('Markdown parsing timed out after 15 seconds'),
        15_000,
      );
      parser.onerror = (event) => fail(`Markdown worker failed: ${event.message}`);
      parser.onmessageerror = () => fail('Could not decode the Markdown worker response');
      parser.onmessage = ({ data }: MessageEvent<{ tree: Root } | { error: string }>) => {
        clearTimeout(deadline);
        if ('error' in data) reject(new Error(data.error));
        else {
          cache.set(text, data.tree);
          if (cache.size > 8) cache.delete(cache.keys().next().value!);
          resolve(data.tree);
        }
      };
      try {
        parser.postMessage(text);
      } catch (error) {
        fail(`Could not send Markdown to the worker: ${String(error)}`);
      }
    });
  });
  pending = result.catch(() => {});
  return result;
}
