import {
  useCallback,
  useContext,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { isContextMenuOnSpanningLinkSelection } from './contextMenuGuard';
import { FileThread, OpenBrief, OpenThread, ThreadDirectory } from './hooks';
import { copyLinkReference, shouldIgnoreLinkClick } from './linkActions';
import { LinkContextMenu } from './LinkContextMenu';
import { planLabel } from './PlanList';
import { isPlanIndexUnavailable, usePlanReference } from './planStore';
import { report } from './report';
import { peerThreadsStore, useRows } from './rows';

export { planReference, remarkPlanIds } from './planIds';

/** A chip naming a plan or brief by its title and stage: a plan opens in its owner thread, while
 * a brief opens in the workspace side pane without jumping threads. A reference to no known
 * document, or to more than one, shows `children` instead — except an explicit plan link while the
 * plan index is cold or failed, which stays clickable to retry. */
export function PlanReference({
  reference,
  fallbackHref,
  onOpen,
  children,
}: {
  reference: string;
  /** Original explicit `plan:`/`brief:`/`artifact:` href for clickable fallback if the index failed. */
  fallbackHref?: string;
  /** Opens this plan through the enclosing surface's link opener (fresh on-demand resolution). */
  onOpen?: () => void;
  children: ReactNode;
}) {
  const plan = usePlanReference(reference);
  const planThreadId = plan?.threadId;
  const liveLocalOwner = useRows((rows) =>
    planThreadId ? rows.threads.get(planThreadId) : undefined,
  );
  const getPeerOwner = useCallback(
    () =>
      planThreadId && !liveLocalOwner
        ? peerThreadsStore.get().find((entry) => entry.id === planThreadId)
        : undefined,
    [planThreadId, liveLocalOwner],
  );
  const livePeerOwner = useSyncExternalStore(
    peerThreadsStore.subscribe,
    getPeerOwner,
    getPeerOwner,
  );
  const openThread = useContext(OpenThread);
  const openBrief = useContext(OpenBrief);
  const directory = useContext(ThreadDirectory);
  const surfaceThread = useContext(FileThread);
  const anchorRef = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  if (!plan) {
    if (
      fallbackHref &&
      onOpen &&
      (openThread || (openBrief && /^brief:/i.test(fallbackHref))) &&
      isPlanIndexUnavailable()
    ) {
      return (
        <a
          href={fallbackHref}
          className="internal-link"
          onClick={(event) => {
            event.preventDefault();
            event.stopPropagation();
            if (shouldIgnoreLinkClick(event.nativeEvent)) return;
            onOpen();
          }}
        >
          {children}
        </a>
      );
    }
    return children;
  }
  const owner =
    liveLocalOwner ?? livePeerOwner ?? directory.find((thread) => thread.id === plan.threadId);
  const kind: 'plan' | 'brief' = plan.kind === 'brief' ? 'brief' : 'plan';
  const copyValue = `[${plan.title}](${kind}:${plan.id})`;
  const disabled = plan.kind === 'brief' ? !openBrief && !openThread : !openThread;
  const activate = () => {
    if (disabled) return;
    if (onOpen) {
      onOpen();
      return;
    }
    if (plan.kind === 'brief' && openBrief) {
      openBrief(plan);
      return;
    }
    openThread?.(plan.threadId, {
      document: {
        id: `plan:${plan.id}`,
        kind: 'plan',
        threadId: plan.threadId,
        artifactId: plan.id,
        artifactKind: plan.kind,
      },
    });
  };
  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        draggable={false}
        className={`message-reference plan-reference ${plan.kind}`}
        data-link-kind={kind}
        data-link-id={plan.id}
        data-link-copy={copyValue}
        data-link-copy-kind="reference"
        data-link-thread={surfaceThread}
        disabled={disabled}
        title={`Open ${plan.title}`}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          if (event.altKey) {
            void copyLinkReference(copyValue, anchorRef.current).catch(
              (err) => void report(err, surfaceThread),
            );
            return;
          }
          activate();
        }}
        onContextMenu={(event) => {
          if (isContextMenuOnSpanningLinkSelection(event.currentTarget, event)) return;
          event.preventDefault();
          event.stopPropagation();
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        <span>{plan.title}</span>
        <span
          className={`plan-state ${plan.kind === 'plan' && plan.state !== 'completed' ? 'active' : plan.kind}`}
        >
          {planLabel(plan, owner)}
        </span>
      </button>
      {menu && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchorRef}
          target={{
            kind: 'plan',
            id: plan.id,
            artifactKind: kind,
            title: plan.title,
            threadId: surfaceThread,
            open: activate,
          }}
          onClose={() => setMenu(undefined)}
        />
      )}
    </>
  );
}
