import { memo } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';

// Labels inside controls allow formatting, but never nested links, buttons, or block layouts.
export const MarkdownLabel = memo(function MarkdownLabel({ text }: { text: string }) {
  return (
    <ReactMarkdown
      remarkPlugins={[remarkGfm]}
      allowedElements={['strong', 'em', 'del', 'code', 'br', 'img']}
      components={{ img: ({ alt }) => alt ?? '' }}
      unwrapDisallowed
    >
      {text}
    </ReactMarkdown>
  );
});
