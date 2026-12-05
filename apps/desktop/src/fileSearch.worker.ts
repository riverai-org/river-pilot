import { fileSearch } from './fileSearch';

let search = fileSearch([]);
self.onmessage = ({ data }: MessageEvent<{ paths?: string[]; query?: string }>) => {
  if (data.paths) search = fileSearch(data.paths);
  if (data.query !== undefined)
    self.postMessage({ query: data.query, results: search(data.query) });
};
