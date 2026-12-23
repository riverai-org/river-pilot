import { useContext, type ComponentProps } from 'react';
import { OpenThread, ThreadTitles, recommendedOptions } from './hooks';
import { ChatTextDirection, chatDir } from './chatTypography';
import { DecisionContext } from './DecisionContext';
import { Markdown } from './Markdown';
import type { NeedsHuman } from './types';

/** What a decision's thread said about it: priority, context, and the choice it would make. */
export function DecisionBrief({
  need,
  cwd,
  references,
  openDocument,
}: {
  need: NeedsHuman | undefined;
  cwd?: string;
  /** Opens a file the context links, as the transcript's messages do. */
  openDocument?(path: string): void;
  references: Omit<ComponentProps<typeof Markdown>, 'text'>;
}) {
  const titles = useContext(ThreadTitles);
  const open = useContext(OpenThread);
  const dir = chatDir(useContext(ChatTextDirection));
  if (!need) return null;
  const priority = need.priority?.toUpperCase();
  const about = need.url.startsWith('thread:') ? need.url.slice('thread:'.length) : undefined;
  const aboutTitle = about && about !== need.threadId ? titles[about] : undefined;
  const options = need.question?.request?.questions?.some((each) => each.options?.length);
  const recommended = recommendedOptions(need);
  return (
    <div className="decision-brief">
      <div className="decision-head">
        {priority && (
          <span className="decision-priority" data-priority={need.priority}>
            {priority}
          </span>
        )}
        <span className="decision-kind">Decision</span>
        {aboutTitle && (
          <button type="button" className="decision-about" onClick={() => open?.(about!)}>
            {aboutTitle}
          </button>
        )}
      </div>
      {need.context && (
        <DecisionContext className="markdown" dir={dir}>
          <Markdown text={need.context} cwd={cwd} {...references} openDocument={openDocument} />
        </DecisionContext>
      )}
      {!!recommended.length && !options && (
        <p className="decision-recommendation">
          <strong>Recommended:</strong> {recommended.join(', ')}
        </p>
      )}
    </div>
  );
}
