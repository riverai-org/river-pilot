import { answerFind, type FindReply, type FindRequest } from './findInChat';

let held: ReadonlyMap<number, string> = new Map();
self.onmessage = ({ data }: MessageEvent<FindRequest>) => {
  const answer = answerFind(data, held);
  held = answer.held;
  self.postMessage({ id: data.id, found: answer.found } satisfies FindReply);
};
