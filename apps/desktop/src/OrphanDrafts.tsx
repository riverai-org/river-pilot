import { useContext, useState, type ReactNode } from 'react';
import { copyText } from './clipboard';
import { launchCommitted, useLaunchCommitted } from './compose';
import {
  discardDraft,
  handleLegacyFailedSend,
  settledDraft,
  type OrphanDraft,
  type StoredDraft,
  useLegacyFailedSends,
  useOrphanDrafts,
} from './composerDrafts';
import { dismissEditorDraft, useOrphanEditorDrafts } from './editorDrafts';
import { DraftRecovery } from './hooks';
import {
  dismissAnswer,
  dismissSubmission,
  uploadsSettled,
  useOrphanSubmissions,
  useRefusedAnswers,
} from './outbox';
import { composerText } from './threadMentions';
import type { Attachment } from './types';

const NO_THREADS: ReadonlySet<string> = new Set();

const sameContents = (a: OrphanDraft | StoredDraft, b: OrphanDraft) =>
  a.text === b.text &&
  a.attachments.length === b.attachments.length &&
  a.attachments.every((attachment, index) => attachment.path === b.attachments[index]?.path);

/**
 * Unsent drafts and messages whose thread is gone, as when another client
 * closed it, and answers the host refused. Each stays on disk until the
 * user restores, resubmits or dismisses it.
 */
export function OrphanDrafts({ fail }: { fail(error: unknown): void }) {
  const recovery = useContext(DraftRecovery);
  const threadIds = recovery?.threadIds ?? NO_THREADS;
  const drafts = useOrphanDrafts(threadIds);
  const messages = useOrphanSubmissions(threadIds);
  const legacy = useLegacyFailedSends();
  const answers = useRefusedAnswers();
  const editors = useOrphanEditorDrafts(threadIds);
  const committed = useLaunchCommitted();
  const [busy, setBusy] = useState<string>();
  if (
    !recovery ||
    (!drafts.length && !messages.length && !legacy.length && !answers.length && !editors.length)
  )
    return null;
  const run = (key: string, action: () => Promise<void>) => {
    setBusy(key);
    void action()
      .catch(fail)
      .finally(() => setBusy(undefined));
  };
  const restore = async (contents: { text: string; attachments: Attachment[] }) => {
    await launchCommitted();
    await recovery.restore(contents);
  };
  return (
    <section className="orphan-drafts" aria-label="Unsent work">
      <h2>Unsent work</h2>
      {drafts.map((orphan) => (
        <Card
          key={`draft:${orphan.threadId}`}
          kind="draft"
          threadId={orphan.threadId}
          text={orphan.text}
          attachments={orphan.attachments}
          copy={() => void copyText(orphan.text).catch(fail)}
          restore={
            committed && busy === undefined
              ? () =>
                  run(orphan.threadId, async () => {
                    await uploadsSettled(orphan.threadId);
                    const saved = await settledDraft(orphan.threadId);
                    if (!saved) return;
                    await restore(saved);
                    await discardDraft(orphan.threadId, saved.rev);
                  })
              : undefined
          }
          dismiss={
            busy === undefined
              ? () =>
                  run(orphan.threadId, async () => {
                    await uploadsSettled(orphan.threadId);
                    const saved = await settledDraft(orphan.threadId);
                    // Anything that landed since the card rendered stays for another look.
                    if (saved && sameContents(saved, orphan))
                      await discardDraft(orphan.threadId, saved.rev);
                  })
              : undefined
          }
        />
      ))}
      {messages.map((message) => {
        const settled = message.state === 'failed' && busy === undefined;
        return (
          <Card
            key={`message:${message.id}`}
            kind="message"
            threadId={message.threadId}
            text={message.prompt}
            attachments={message.attachments}
            note={message.state === 'failed' ? undefined : 'Delivering…'}
            copy={() => void copyText(message.prompt).catch(fail)}
            restore={
              settled && committed
                ? () =>
                    run(message.id, async () => {
                      await restore({ text: message.prompt, attachments: message.attachments });
                      await dismissSubmission(message.id);
                    })
                : undefined
            }
            dismiss={
              settled
                ? () =>
                    run(message.id, async () => {
                      await dismissSubmission(message.id);
                    })
                : undefined
            }
          />
        );
      })}
      {answers.map((answer) => {
        const text = Object.values(answer.answers)
          .map((reply) =>
            reply.skipped
              ? 'Skipped'
              : [...reply.selected, reply.text].filter((part) => part.trim()).join(' · '),
          )
          .join('\n');
        return (
          <Card
            key={`answer:${answer.id}`}
            kind="answer"
            threadId={answer.threadId}
            text={text}
            attachments={[]}
            note={`Answer not recorded: ${answer.failed}`}
            copy={() => void copyText(text).catch(fail)}
            dismiss={
              busy === undefined
                ? () =>
                    run(answer.id, async () => {
                      await dismissAnswer(answer.id);
                    })
                : undefined
            }
          />
        );
      })}
      {editors.map((orphan) => (
        <Card
          key={`${orphan.noun}:${orphan.threadId}`}
          kind={orphan.noun}
          threadId={orphan.threadId}
          text={orphan.text}
          attachments={[]}
          note={`${{ instructions: 'Instructions', scratchpad: 'Scratchpad', plan: 'New plan' }[orphan.noun]} not saved before the thread was deleted.`}
          copy={() => void copyText(orphan.text).catch(fail)}
          dismiss={() => dismissEditorDraft(orphan)}
        />
      ))}
      {legacy.map((send) => (
        <Card
          key={`legacy:${send.id}`}
          kind="legacy"
          threadId={send.threadId}
          text={send.text}
          attachments={send.attachments}
          note="Not sent by an earlier version of River Pilot. The host may have received it; check the thread before sending it again."
          copy={() => void copyText(send.text).catch(fail)}
          dismiss={() => handleLegacyFailedSend(send.id)}
        />
      ))}
    </section>
  );
}

function Card({
  kind,
  threadId,
  text,
  attachments,
  note,
  copy,
  restore,
  dismiss,
}: {
  kind: 'draft' | 'message' | 'legacy' | 'answer' | 'instructions' | 'scratchpad' | 'plan';
  threadId: string;
  text: string;
  attachments: Attachment[];
  note?: ReactNode;
  copy(): void;
  restore?: () => void;
  dismiss?: () => void;
}) {
  return (
    <article
      className="orphan-draft"
      data-kind={kind}
      data-thread-id={threadId}
      aria-label={
        kind === 'draft'
          ? 'Unsent draft'
          : kind === 'answer'
            ? 'Unsent answer'
            : kind === 'instructions'
              ? 'Unsaved instructions'
              : kind === 'scratchpad'
                ? 'Unsaved scratchpad'
                : kind === 'plan'
                  ? 'Unsaved plan'
                  : 'Unsent message'
      }
    >
      {text.trim() && <p className="orphan-draft-text">{composerText(text).shown}</p>}
      {attachments.length > 0 && (
        <p className="muted">📎 {attachments.map((attachment) => attachment.name).join(', ')}</p>
      )}
      {note && <p className="muted">{note}</p>}
      <div className="orphan-draft-actions">
        <button
          type="button"
          disabled={!text.trim()}
          onClick={() => {
            copy();
          }}
        >
          Copy
        </button>
        {(kind === 'draft' || kind === 'message') && (
          <button
            type="button"
            disabled={!restore}
            onClick={() => {
              restore?.();
            }}
          >
            Restore into a new thread
          </button>
        )}
        <button
          type="button"
          disabled={!dismiss}
          onClick={() => {
            dismiss?.();
          }}
        >
          Dismiss
        </button>
      </div>
    </article>
  );
}
