import { useContext, useLayoutEffect, useState, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';
import { FileThread } from './hooks';
import { Markdown } from './Markdown';
import { openLink, type LinkOpeners } from './openLink';
import { livePreview, type LivePreviewHost } from './livePreview';
import { report } from './report';
import { useLinkOpeners } from './useLinkOpeners';

type Block = { element: HTMLElement; source: string; key: string };

/** The live preview's rendered blocks, which `LivePreviewBlocks` portals Markdown into. */
class BlockRegistry implements LivePreviewHost {
  private blocks = new Map<HTMLElement, Block>();
  private snapshot: readonly Block[] = [];
  private listeners = new Set<() => void>();
  private count = 0;
  private openers: LinkOpeners = {};
  private threadId?: string;
  /** Where links open and which thread owns failed lookups; the latest the component rendered with. */
  setOpeners(openers: LinkOpeners, threadId?: string) {
    this.openers = openers;
    this.threadId = threadId;
  }
  render(element: HTMLElement, source: string) {
    this.blocks.set(element, { element, source, key: String(this.count++) });
    this.changed();
  }
  release(element: HTMLElement) {
    if (this.blocks.delete(element)) this.changed();
  }
  open(href: string, _anchor?: HTMLElement, options?: { externalBrowser?: boolean }) {
    void openLink(
      href,
      options?.externalBrowser ? { ...this.openers, externalBrowser: true } : this.openers,
    ).catch((error: unknown) => report(error, this.threadId));
  }
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  getSnapshot = () => this.snapshot;
  private changed() {
    this.snapshot = [...this.blocks.values()];
    for (const listener of this.listeners) listener();
  }
}

export type LivePreview = {
  /** The CodeMirror extension; stable for the component's lifetime. */
  extension: ReturnType<typeof livePreview>;
  registry: BlockRegistry;
};

/** A live preview whose blocks render with the document preview's Markdown. */
export function useLivePreview(openDocument?: (path: string) => void, active = true): LivePreview {
  const thread = useContext(FileThread);
  const openers = useLinkOpeners(openDocument, active);
  const [preview] = useState(() => {
    const registry = new BlockRegistry();
    return { registry, extension: livePreview(registry) };
  });
  useLayoutEffect(() => preview.registry.setOpeners(openers, thread), [preview, openers, thread]);
  return preview;
}

export function LivePreviewBlocks({
  preview,
  cwd,
  host,
  openDocument,
}: {
  preview: LivePreview;
  cwd?: string;
  /** The host the document is on; `null` for this machine; absent to take the surface's `FileHost`. */
  host?: string | null;
  openDocument?(path: string): void;
}) {
  const { registry } = preview;
  const blocks = useSyncExternalStore(registry.subscribe, registry.getSnapshot);
  return blocks.map((block) =>
    createPortal(
      <Markdown text={block.source} cwd={cwd} host={host} openDocument={openDocument} />,
      block.element,
      block.key,
    ),
  );
}
