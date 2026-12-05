// @vitest-environment jsdom
import { act, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ActionMenu, below, type MenuPlace } from '../src/ActionMenu';
import { Lightbox } from '../src/Lightbox';

const ran: string[] = [];

function Menu({ preserveSelection = false }: { preserveSelection?: boolean } = {}) {
  const [at, setAt] = useState<MenuPlace>();
  return (
    <>
      <button
        type="button"
        className="trigger"
        onClick={(event) => setAt(below(event.currentTarget))}
      >
        Open
      </button>
      {at && (
        <ActionMenu
          at={at}
          label="Actions"
          actions={['One', 'Two', 'Three'].map((label) => ({ label, run: () => ran.push(label) }))}
          close={() => setAt(undefined)}
          preserveSelection={preserveSelection}
        />
      )}
    </>
  );
}

beforeEach(() => {
  ran.length = 0;
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
});
afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

async function open(host: HTMLElement) {
  const root = createRoot(host);
  await act(async () => root.render(<Menu />));
  const trigger = host.querySelector<HTMLButtonElement>('.trigger')!;
  trigger.focus();
  await act(async () => trigger.click());
  return trigger;
}

const key = (key: string) =>
  act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
  });

it('opens on its first item, moves with the arrow keys, and gives focus back on Escape', async () => {
  const host = document.createElement('div');
  document.body.append(host);
  const trigger = await open(host);
  expect(document.activeElement?.textContent).toBe('One');
  await key('ArrowDown');
  await key('ArrowDown');
  expect(document.activeElement?.textContent).toBe('Three');
  await key('ArrowDown');
  expect(document.activeElement?.textContent).toBe('One');
  await key('End');
  expect(document.activeElement?.textContent).toBe('Three');
  await key('Escape');
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(trigger);
  expect(ran).toEqual([]);
});

it('runs the chosen item and gives focus back to what opened it', async () => {
  const host = document.createElement('div');
  document.body.append(host);
  const trigger = await open(host);
  await key('ArrowUp');
  await act(async () => (document.activeElement as HTMLElement).click());
  expect(ran).toEqual(['Three']);
  expect(document.activeElement).toBe(trigger);
});

it('opens inside the modal dialog that holds its content, which is the only part not inert', async () => {
  const dialog = document.createElement('dialog');
  dialog.setAttribute('open', '');
  document.body.append(dialog);
  await open(dialog);
  expect(dialog.querySelector('[role="menu"]')).not.toBeNull();
});

it('closes only itself on Escape inside a lightbox', async () => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  let closed = 0;
  function Boxed() {
    const anchor = useRef<HTMLDivElement>(null);
    return (
      <div ref={anchor}>
        <Lightbox
          className="test"
          label="Box"
          closeLabel="Close"
          anchor={anchor}
          close={() => closed++}
        >
          <Menu />
        </Lightbox>
      </div>
    );
  }
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<Boxed />));
  const trigger = document.querySelector<HTMLButtonElement>('dialog .trigger')!;
  trigger.focus();
  await act(async () => trigger.click());
  expect(document.querySelector('dialog [role="menu"]')).not.toBeNull();
  await key('Escape');
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(closed).toBe(0);
  await key('Escape');
  expect(closed).toBe(1);
  await act(async () => root.unmount());
});

it('exposes aria-activedescendant on keyboard nav when preserveSelection is set, consumes Enter/Space/Escape, and restores focus', async () => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  let closed = 0;
  const leaked: string[] = [];
  function Boxed() {
    const anchor = useRef<HTMLDivElement>(null);
    return (
      <div ref={anchor} onKeyDown={(event) => leaked.push(event.key)}>
        <Lightbox
          className="test"
          label="Box"
          closeLabel="Close"
          anchor={anchor}
          close={() => closed++}
        >
          <Menu preserveSelection />
        </Lightbox>
      </div>
    );
  }
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<Boxed />));
  const trigger = document.querySelector<HTMLButtonElement>('dialog .trigger')!;
  trigger.focus();
  await act(async () => trigger.click());
  const menu = document.querySelector<HTMLElement>('dialog [role="menu"]')!;
  expect(menu).not.toBeNull();
  // Opening does not steal focus on mount.
  expect(document.activeElement).toBe(trigger);
  // Enter before any item is active is swallowed and does not leak or close.
  await key('Enter');
  expect(document.querySelector('dialog [role="menu"]')).not.toBeNull();
  expect(ran).toEqual([]);
  expect(leaked).toEqual([]);

  // ArrowUp focuses the menu container and exposes the active item via aria-activedescendant.
  await key('ArrowUp');
  const activeThree = document.querySelector<HTMLElement>('[role="menuitem"][data-active="true"]')!;
  expect(activeThree.textContent).toBe('Three');
  expect(activeThree.id).toBeTruthy();
  expect(document.activeElement).toBe(menu);
  expect(menu.getAttribute('aria-activedescendant')).toBe(activeThree.id);

  // Modified Enter (Cmd+Enter) is swallowed without running or leaking.
  await act(async () => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(ran).toEqual([]);
  expect(leaked).toEqual([]);
  expect(document.querySelector('dialog [role="menu"]')).not.toBeNull();

  // Escape closes only the menu (not the lightbox) and restores focus to trigger.
  await key('Escape');
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(closed).toBe(0);
  expect(document.activeElement).toBe(trigger);
  expect(leaked).toEqual([]);

  // Re-open, navigate via ArrowDown, and run the second item with Enter.
  await act(async () => trigger.click());
  await key('ArrowDown');
  const activeOne = document.querySelector<HTMLElement>('[role="menuitem"][data-active="true"]')!;
  expect(activeOne.textContent).toBe('One');
  expect(document.querySelector('[role="menu"]')?.getAttribute('aria-activedescendant')).toBe(
    activeOne.id,
  );
  await key('ArrowDown');
  const activeTwo = document.querySelector<HTMLElement>('[role="menuitem"][data-active="true"]')!;
  expect(activeTwo.textContent).toBe('Two');
  expect(document.querySelector('[role="menu"]')?.getAttribute('aria-activedescendant')).toBe(
    activeTwo.id,
  );
  await key('Enter');
  expect(ran).toEqual(['Two']);
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(trigger);
  expect(leaked).toEqual([]);
  await act(async () => root.unmount());
});

it('preserves surviving selection across focus restoration after keyboard Copy, without resurrecting deliberate clears', async () => {
  function SelectionMenu() {
    const [at, setAt] = useState<MenuPlace>();
    return (
      <>
        <p className="prose">Selected phrase here</p>
        <button
          type="button"
          className="trigger"
          onClick={(event) => setAt(below(event.currentTarget))}
        >
          Open
        </button>
        {at && (
          <ActionMenu
            at={at}
            label="Actions"
            preserveSelection
            actions={[
              { label: 'Copy', run: () => ran.push('Copy') },
              {
                label: 'Quote',
                run: () => {
                  document.getSelection()?.removeAllRanges();
                  ran.push('Quote');
                },
              },
            ]}
            close={() => setAt(undefined)}
          />
        )}
      </>
    );
  }
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<SelectionMenu />));
  const trigger = host.querySelector<HTMLButtonElement>('.trigger')!;
  const prose = host.querySelector<HTMLParagraphElement>('.prose')!.firstChild as Text;

  // Simulate WebKitGTK clearing the document selection whenever focus moves to trigger.
  const nativeFocus = trigger.focus.bind(trigger);
  vi.spyOn(trigger, 'focus').mockImplementation((options?: FocusOptions) => {
    nativeFocus(options);
    document.getSelection()?.removeAllRanges();
  });

  const selectProse = () => {
    const range = document.createRange();
    range.setStart(prose, 0);
    range.setEnd(prose, 'Selected phrase'.length);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
  };

  // 1. Copy via keyboard keeps the selection alive even though restoring focus clears it.
  trigger.focus();
  selectProse();
  await act(async () => trigger.click());
  await key('ArrowDown');
  await key('Enter');
  expect(ran).toEqual(['Copy']);
  expect(document.activeElement).toBe(trigger);
  expect(document.getSelection()?.toString()).toBe('Selected phrase');

  // 2. Quote deliberately clears the selection; focus restoration must not resurrect it.
  await act(async () => trigger.click());
  await key('ArrowDown');
  await key('ArrowDown');
  await key('Enter');
  expect(ran).toEqual(['Copy', 'Quote']);
  expect(document.activeElement).toBe(trigger);
  expect(document.getSelection()?.toString()).toBe('');

  await act(async () => root.unmount());
});
