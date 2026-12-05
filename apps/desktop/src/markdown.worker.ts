import { parseMarkdownTree } from './markdownTree';

self.onmessage = ({ data }: MessageEvent<string>) => {
  try {
    self.postMessage({ tree: parseMarkdownTree(data) });
  } catch (error) {
    self.postMessage({ error: String(error) });
  }
};
