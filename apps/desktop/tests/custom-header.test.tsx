// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defaultConfig } from '../src/types';

const invokeMock = vi.fn();
const listenMock = vi.fn();
const minimizeMock = vi.fn();
const toggleMaximizeMock = vi.fn();
const closeMock = vi.fn();
const isMaximizedMock = vi.fn();
const startResizeDraggingMock = vi.fn();
const resizeListeners: (() => void)[] = [];

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    minimize: () => minimizeMock(),
    toggleMaximize: () => toggleMaximizeMock(),
    close: () => closeMock(),
    isMaximized: () => isMaximizedMock(),
    startResizeDragging: (direction: string) => startResizeDraggingMock(direction),
    onResized: (callback: () => void) => {
      resizeListeners.push(callback);
      return Promise.resolve(() => {
        const index = resizeListeners.indexOf(callback);
        if (index >= 0) resizeListeners.splice(index, 1);
      });
    },
  }),
}));

import { COMPACT_MENU_BELOW, CustomMenuBar, type CustomMenuBarProps } from '../src/CustomMenuBar';
import { WindowControls, useWindowMaximized } from '../src/WindowControls';
import { RenderFailure } from '../src/RenderFailure';
import { WindowResizeEdges } from '../src/WindowResizeEdges';
import { attachFrameKeys, deliverFrameKey, onFrameKey } from '../src/frameKeys';
import { isDisplacedMenuShortcut, resolve } from '../src/keys';

function setWidth(width: number) {
  Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: width });
  window.dispatchEvent(new Event('resize'));
}

function makeMenuProps(overrides: Partial<CustomMenuBarProps> = {}): CustomMenuBarProps {
  return {
    config: defaultConfig,
    hasThread: true,
    canOpenFile: true,
    canSplit: true,
    inSplit: false,
    canNavigateBack: true,
    canNavigateForward: false,
    devDebug: false,
    newThread: vi.fn(),
    newThreadDialog: vi.fn(),
    importSessions: vi.fn(),
    stopAll: vi.fn(),
    resumeAll: vi.fn(),
    openSettings: vi.fn(),
    quit: vi.fn(),
    refreshThread: vi.fn(),
    refreshAll: vi.fn(),
    openAllWork: vi.fn(),
    checkUpdates: vi.fn(),
    openNextMessageDebug: vi.fn(),
    toggleInlineTabStatus: vi.fn(),
    fail: vi.fn(),
    ...overrides,
  };
}

beforeEach(() => {
  invokeMock.mockReset().mockResolvedValue(undefined);
  listenMock.mockReset().mockResolvedValue(() => {});
  minimizeMock.mockReset().mockResolvedValue(undefined);
  toggleMaximizeMock.mockReset().mockResolvedValue(undefined);
  closeMock.mockReset().mockResolvedValue(undefined);
  isMaximizedMock.mockReset().mockResolvedValue(false);
  startResizeDraggingMock.mockReset().mockResolvedValue(undefined);
  resizeListeners.length = 0;
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('navigator', { platform: 'Linux x86_64' });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  setWidth(1280);
});

afterEach(() => {
  document.body.innerHTML = '';
  delete document.documentElement.dataset.customHeader;
  delete document.documentElement.dataset.linux;
  delete document.documentElement.dataset.windows;
  delete document.documentElement.dataset.maximized;
  vi.unstubAllGlobals();
});

describe('CustomMenuBar', () => {
  it('renders the 5 Linux/Windows-aligned top-level menus and hides Debug in release builds', async () => {
    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    await act(async () => root.render(<CustomMenuBar {...makeMenuProps()} />));

    const menubar = host.querySelector<HTMLElement>('.custom-menu-bar');
    expect(menubar?.tagName).toBe('DIV');
    expect(menubar?.getAttribute('role')).toBe('menubar');
    const triggers = [...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')];
    expect(triggers.map((button) => button.textContent)).toEqual([
      'File',
      'Edit',
      'View',
      'Go',
      'Help',
    ]);
    // macOS application menu is broken up, not rendered as a top-level River Pilot menu.
    expect(triggers.some((button) => button.textContent === 'River Pilot')).toBe(false);

    await act(async () => root.render(<CustomMenuBar {...makeMenuProps({ devDebug: true })} />));
    const devTriggers = [...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')];
    expect(devTriggers.map((button) => button.textContent)).toEqual([
      'File',
      'Edit',
      'View',
      'Go',
      'Help',
      'Debug',
    ]);
    await act(async () => root.unmount());
  });

  it('shows Ctrl+Y for Redo on Windows and Ctrl+Shift+Z on Linux', async () => {
    for (const [platform, expectedRedo] of [
      ['Win32', 'Ctrl+Y'],
      ['Linux x86_64', 'Ctrl+Shift+Z'],
    ] as const) {
      vi.stubGlobal('navigator', { platform });
      const host = document.createElement('div');
      document.body.append(host);
      const root = createRoot(host);
      await act(async () => root.render(<CustomMenuBar {...makeMenuProps()} />));

      const editTrigger = [
        ...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger'),
      ].find((button) => button.textContent === 'Edit')!;
      await act(async () => editTrigger.click());
      const redoItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (item) => item.textContent?.includes('Redo'),
      )!;
      expect(redoItem.querySelector('kbd')?.textContent).toBe(expectedRedo);
      await act(async () => redoItem.click());
      expect(invokeMock).toHaveBeenCalledWith('execute_edit_command', { command: 'redo' });

      invokeMock.mockClear();
      await act(async () => root.unmount());
      host.remove();
    }
  });

  it('opens menus, switches on hover and ArrowRight/ArrowLeft, and dispatches actions', async () => {
    const props = makeMenuProps();
    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    await act(async () => root.render(<CustomMenuBar {...props} />));

    const trigger = (name: string) =>
      [...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')].find(
        (button) => button.textContent === name,
      )!;

    // Open File menu and click Settings… (moved from macOS River Pilot menu to File).
    await act(async () => trigger('File').click());
    expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('File menu');
    const settingsItem = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
    ].find((item) => item.textContent?.includes('Settings…'))!;
    expect(settingsItem).toBeTruthy();
    await act(async () => settingsItem.click());
    expect(props.openSettings).toHaveBeenCalledWith({ page: 'general' });
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Open File, switch to Edit with ArrowRight, then run Copy (calls execute_edit_command).
    await act(async () => trigger('File').click());
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    });
    expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('Edit menu');
    const copyItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (item) => item.textContent?.includes('Copy'),
    )!;
    await act(async () => copyItem.click());
    expect(invokeMock).toHaveBeenCalledWith('execute_edit_command', { command: 'copy' });

    // Open View and switch to Help on hover, then run About River Pilot.
    await act(async () => trigger('View').click());
    expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('View menu');
    await act(async () => {
      trigger('Help').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('Help menu');
    const aboutItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (item) => item.textContent?.includes('About River Pilot'),
    )!;
    await act(async () => aboutItem.click());
    expect(props.openSettings).toHaveBeenCalledWith({ page: 'about' });
    await act(async () => root.unmount());
  });

  it('collapses into a compact menu button below COMPACT_MENU_BELOW and drills into submenus', async () => {
    const props = makeMenuProps();
    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    setWidth(COMPACT_MENU_BELOW - 100);
    await act(async () => root.render(<CustomMenuBar {...props} />));

    expect(host.querySelectorAll('.custom-menu-trigger').length).toBe(0);
    const compact = host.querySelector<HTMLButtonElement>('.custom-menu-compact')!;
    expect(compact).toBeTruthy();

    await act(async () => compact.click());
    const viewEntry = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (item) => item.textContent?.startsWith('View'),
    )!;
    await act(async () => viewEntry.click());

    expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('View menu');
    const reloadItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (item) => item.textContent?.includes('Reload Window'),
    )!;
    await act(async () => reloadItem.click());
    expect(invokeMock).toHaveBeenCalledWith('reload_window');
    await act(async () => root.unmount());
  });

  it('preserves text selection through compact menu and File -> Edit navigation', async () => {
    // Simulate WebKitGTK/WebView clearing the active text selection whenever focus moves.
    const originalFocus = HTMLElement.prototype.focus;
    const focusSpy = vi.spyOn(HTMLElement.prototype, 'focus').mockImplementation(function (
      this: HTMLElement,
      options?: FocusOptions,
    ) {
      if (document.activeElement !== this) document.getSelection()?.removeAllRanges();
      return originalFocus.call(this, options);
    });
    try {
      const selectParagraph = (paragraph: HTMLParagraphElement) => {
        const range = document.createRange();
        range.selectNodeContents(paragraph);
        const selection = document.getSelection()!;
        selection.removeAllRanges();
        selection.addRange(range);
      };

      const host = document.createElement('div');
      const paragraph = document.createElement('p');
      paragraph.textContent = 'Selected content for copy';
      document.body.append(paragraph, host);
      const root = createRoot(host);

      // 1. Compact menu -> Edit -> Copy keeps selection intact.
      setWidth(COMPACT_MENU_BELOW - 100);
      await act(async () => root.render(<CustomMenuBar {...makeMenuProps()} />));
      selectParagraph(paragraph);
      expect(document.getSelection()?.toString()).toBe('Selected content for copy');

      await act(async () => host.querySelector<HTMLButtonElement>('.custom-menu-compact')!.click());
      const editCategory = [
        ...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ].find((item) => item.textContent?.startsWith('Edit'))!;
      await act(async () => editCategory.click());
      expect(document.getSelection()?.toString()).toBe('Selected content for copy');
      const compactCopy = [
        ...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ].find((item) => item.textContent?.includes('Copy'))!;
      await act(async () => compactCopy.click());
      expect(document.getSelection()?.toString()).toBe('Selected content for copy');
      expect(invokeMock).toHaveBeenCalledWith('execute_edit_command', { command: 'copy' });

      // 2. Wide inline menu: File -> hover Edit -> Copy keeps selection intact.
      invokeMock.mockClear();
      await act(async () => setWidth(1280));
      await act(async () => root.render(<CustomMenuBar {...makeMenuProps()} />));
      selectParagraph(paragraph);
      const trigger = (name: string) =>
        [...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')].find(
          (button) => button.textContent === name,
        )!;
      await act(async () => trigger('File').click());
      await act(async () => {
        trigger('Edit').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      });
      expect(document.getSelection()?.toString()).toBe('Selected content for copy');
      const inlineCopy = [
        ...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ].find((item) => item.textContent?.includes('Copy'))!;
      await act(async () => inlineCopy.click());
      expect(document.getSelection()?.toString()).toBe('Selected content for copy');
      expect(invokeMock).toHaveBeenCalledWith('execute_edit_command', { command: 'copy' });
      await act(async () => root.unmount());
    } finally {
      focusSpy.mockRestore();
    }
  });

  it('keeps the menu closed after resizing wide -> narrow -> wide', async () => {
    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    setWidth(1280);
    await act(async () => root.render(<CustomMenuBar {...makeMenuProps()} />));

    const fileTrigger = [...host.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')].find(
      (button) => button.textContent === 'File',
    )!;
    await act(async () => fileTrigger.click());
    expect(document.querySelector('[role="menu"]')).not.toBeNull();

    // Crossing below the compact threshold closes and clears the open menu state.
    await act(async () => setWidth(COMPACT_MENU_BELOW - 100));
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Resizing back to wide must not reopen the stale menu.
    await act(async () => setWidth(1280));
    expect(document.querySelector('[role="menu"]')).toBeNull();
    await act(async () => root.unmount());
  });
});

describe('Custom header preview frame menu shortcuts', () => {
  it.each(['Linux x86_64', 'Win32'])(
    'forwards displaced menu shortcuts from a focused preview iframe without double-firing or quoting (%s)',
    (platform) => {
      vi.stubGlobal('navigator', { platform });
      document.documentElement.dataset.customHeader = '';
      const iframe = document.createElement('iframe');
      iframe.tabIndex = 0;
      document.body.append(iframe);

      const frameEvents: string[] = [];
      const windowEvents: string[] = [];
      const stopFrame = onFrameKey(iframe, (event) => frameEvents.push(event.key));
      const onWindowKey = (event: KeyboardEvent) => windowEvents.push(event.key);
      window.addEventListener('keydown', onWindowKey);

      try {
        const forward = (event: KeyboardEvent) => isDisplacedMenuShortcut(defaultConfig, event);

        // Focus outside the iframe: deliverFrameKey does nothing (no double-fire).
        expect(
          deliverFrameKey(
            {
              key: ',',
              code: 'Comma',
              metaKey: false,
              ctrlKey: true,
              shiftKey: false,
              altKey: false,
              repeat: false,
            },
            forward,
          ),
        ).toBe(false);
        expect(windowEvents).toEqual([]);

        // Focus inside the iframe: displaced menu shortcuts (Ctrl+,, Ctrl+W, Ctrl+Q) reach window.
        iframe.focus();
        expect(document.activeElement).toBe(iframe);
        for (const [key, code] of [
          [',', 'Comma'],
          ['w', 'KeyW'],
          ['q', 'KeyQ'],
        ] as const) {
          expect(
            deliverFrameKey(
              {
                key,
                code,
                metaKey: false,
                ctrlKey: true,
                shiftKey: false,
                altKey: false,
                repeat: false,
              },
              forward,
            ),
          ).toBe(true);
        }
        expect(windowEvents).toEqual([',', 'w', 'q']);

        // Non-menu shortcut (Ctrl+E quote_selection) stays scoped to the iframe handler only.
        deliverFrameKey(
          {
            key: 'e',
            code: 'KeyE',
            metaKey: false,
            ctrlKey: true,
            shiftKey: false,
            altKey: false,
            repeat: false,
          },
          forward,
        );
        expect(frameEvents).toEqual([',', 'w', 'q', 'e']);
        expect(windowEvents).toEqual([',', 'w', 'q']);

        // Native-handled Windows menu chords (SetHandled(true)) dispatch once even when
        // focus is outside a preview iframe, so Ctrl+R / Ctrl+Shift+R keep working globally.
        iframe.blur();
        const input = document.createElement('input');
        document.body.append(input);
        input.focus();
        expect(
          deliverFrameKey(
            {
              key: 'r',
              code: 'KeyR',
              metaKey: false,
              ctrlKey: true,
              shiftKey: false,
              altKey: false,
              repeat: false,
              handled: true,
            },
            forward,
          ),
        ).toBe(true);
        expect(windowEvents).toEqual([',', 'w', 'q', 'r']);
      } finally {
        window.removeEventListener('keydown', onWindowKey);
        stopFrame();
      }
    },
  );

  it('resolves handled function-key menu chords in focused editors and unregistered iframes', () => {
    vi.stubGlobal('navigator', { platform: 'Win32' });
    document.documentElement.dataset.customHeader = '';
    const customConfig = {
      ...defaultConfig,
      keybindings: {
        chords: {
          refresh_thread: ['f5'],
          refresh_all: ['shift+f5'],
        },
        bindings: {},
        errors: [],
      },
    };
    const resolved: (string | null)[] = [];
    const onWindowKey = (event: KeyboardEvent) => {
      resolved.push(resolve(customConfig, event)?.action ?? null);
    };
    window.addEventListener('keydown', onWindowKey);

    const textarea = document.createElement('textarea');
    const plainIframe = document.createElement('iframe');
    plainIframe.tabIndex = 0;
    document.body.append(textarea, plainIframe);

    try {
      // 1. Focused editor: bare F5 and Shift+F5 menu shortcuts resolve instead of being dropped.
      textarea.focus();
      expect(document.activeElement).toBe(textarea);
      expect(
        deliverFrameKey({
          key: 'F5',
          code: '',
          metaKey: false,
          ctrlKey: false,
          shiftKey: false,
          altKey: false,
          repeat: false,
          handled: true,
        }),
      ).toBe(true);
      expect(
        deliverFrameKey({
          key: 'F5',
          code: '',
          metaKey: false,
          ctrlKey: false,
          shiftKey: true,
          altKey: false,
          repeat: false,
          handled: true,
        }),
      ).toBe(true);
      expect(resolved).toEqual(['refresh_thread', 'refresh_all']);

      // 2. Focused unregistered iframe (no preview handler): handled Ctrl+, routes to window.
      resolved.length = 0;
      plainIframe.focus();
      expect(document.activeElement).toBe(plainIframe);
      expect(
        deliverFrameKey({
          key: ',',
          code: '',
          metaKey: false,
          ctrlKey: true,
          shiftKey: false,
          altKey: false,
          repeat: false,
          handled: true,
        }),
      ).toBe(true);
      expect(resolved).toEqual(['settings']);
    } finally {
      window.removeEventListener('keydown', onWindowKey);
    }
  });

  it('signals set_frame_keys_ready on Windows only while attachFrameKeys listener is active', async () => {
    vi.stubGlobal('navigator', { platform: 'Win32' });
    let resolveListen!: (unlisten: () => void) => void;
    const unlisten = vi.fn();
    listenMock.mockImplementationOnce(
      () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    );

    const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

    // 1. Not signaled until listen() resolves, then cleared on detach.
    const detach = attachFrameKeys();
    await flush();
    expect(invokeMock).not.toHaveBeenCalledWith('set_frame_keys_ready', { ready: true });
    resolveListen(unlisten);
    await flush();
    expect(invokeMock).toHaveBeenCalledWith('set_frame_keys_ready', { ready: true });

    detach();
    expect(invokeMock).toHaveBeenCalledWith('set_frame_keys_ready', { ready: false });
    await flush();
    expect(unlisten).toHaveBeenCalledOnce();

    // 2. Detaching before listen() resolves never enables native interception.
    invokeMock.mockClear();
    const unlistenEarly = vi.fn();
    listenMock.mockImplementationOnce(
      () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    );
    const detachEarly = attachFrameKeys();
    await flush();
    detachEarly();
    resolveListen(unlistenEarly);
    await flush();
    expect(invokeMock).not.toHaveBeenCalledWith('set_frame_keys_ready', { ready: true });
    expect(unlistenEarly).toHaveBeenCalledOnce();
  });
});

describe('WindowControls and WindowResizeEdges', () => {
  it('tracks maximized state and invokes minimize, toggleMaximize, and close', async () => {
    const fail = vi.fn();
    function Harness() {
      const maximized = useWindowMaximized(true, fail);
      return (
        <>
          <WindowControls maximized={maximized} fail={fail} />
          <WindowResizeEdges active={!maximized} fail={fail} />
        </>
      );
    }

    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    await act(async () => root.render(<Harness />));

    expect(host.querySelectorAll('.window-resize-edge').length).toBe(8);
    expect(document.documentElement.dataset.maximized).toBeUndefined();

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[aria-label="Minimize"]')!.click();
      host.querySelector<HTMLButtonElement>('[aria-label="Maximize"]')!.click();
      host.querySelector<HTMLButtonElement>('[aria-label="Close"]')!.click();
    });
    expect(minimizeMock).toHaveBeenCalledTimes(1);
    expect(toggleMaximizeMock).toHaveBeenCalledTimes(1);
    expect(closeMock).toHaveBeenCalledTimes(1);

    // Resize edge pointer-down triggers Tauri startResizeDragging.
    const eastEdge = host.querySelector<HTMLDivElement>('[data-resize-direction="East"]')!;
    await act(async () => {
      eastEdge.dispatchEvent(new MouseEvent('pointerdown', { button: 0, bubbles: true }));
    });
    expect(startResizeDraggingMock).toHaveBeenCalledWith('East');

    // Transitioning to maximized flips Maximize -> Restore and removes resize edges.
    isMaximizedMock.mockResolvedValue(true);
    await act(async () => {
      for (const listener of resizeListeners) listener();
    });
    expect(host.querySelector('[aria-label="Restore"]')).toBeTruthy();
    expect(host.querySelectorAll('.window-resize-edge').length).toBe(0);
    expect(document.documentElement.dataset.maximized).toBe('true');
    await act(async () => root.unmount());
  });

  it('portals window controls into the topmost open modal dialog without dismissing it', async () => {
    const fail = vi.fn();
    const header = document.createElement('div');
    const dialog = document.createElement('dialog');
    const dialogClicked = vi.fn();
    dialog.addEventListener('click', (event) => {
      if (event.target === event.currentTarget) dialogClicked();
    });
    document.body.append(header, dialog);

    const root = createRoot(header);
    await act(async () => root.render(<WindowControls maximized={false} fail={fail} />));
    expect(header.querySelectorAll('.window-control').length).toBe(3);
    expect(dialog.querySelectorAll('.window-control').length).toBe(0);

    // Opening a modal dialog moves window controls into its top-layer subtree and leaves a spacer.
    await act(async () => {
      dialog.setAttribute('open', '');
      await new Promise((resolveTick) => setTimeout(resolveTick, 0));
    });
    expect(header.querySelector('.window-controls-spacer')).toBeTruthy();
    expect(header.querySelectorAll('.window-control').length).toBe(0);
    expect(dialog.querySelectorAll('.window-control').length).toBe(3);
    expect(document.querySelectorAll('.window-control').length).toBe(3);

    // Clicking Minimize/Maximize/Close inside the modal works and does not trigger dialog dismiss.
    await act(async () => {
      dialog.querySelector<HTMLButtonElement>('[aria-label="Minimize"]')!.click();
      dialog.querySelector<HTMLButtonElement>('[aria-label="Maximize"]')!.click();
      dialog.querySelector<HTMLButtonElement>('[aria-label="Close"]')!.click();
    });
    expect(minimizeMock).toHaveBeenCalledTimes(1);
    expect(toggleMaximizeMock).toHaveBeenCalledTimes(1);
    expect(closeMock).toHaveBeenCalledTimes(1);
    expect(dialogClicked).not.toHaveBeenCalled();

    // Closing the modal returns the controls cleanly to the header.
    await act(async () => {
      dialog.removeAttribute('open');
      await new Promise((resolveTick) => setTimeout(resolveTick, 0));
    });
    expect(dialog.querySelectorAll('.window-control').length).toBe(0);
    expect(header.querySelectorAll('.window-control').length).toBe(3);
    expect(header.querySelector('.window-controls-spacer')).toBeNull();
    await act(async () => root.unmount());
  });
});

describe('RenderFailure frameless close button', () => {
  it.each(['Linux x86_64', 'Win32'])(
    'renders a Close button when the whole window fails (%s)',
    async (platform) => {
      vi.stubGlobal('navigator', { platform });
      document.documentElement.dataset.customHeader = '';
      const spy = vi.spyOn(console, 'error').mockImplementation(() => {});
      function Boom(): never {
        throw new Error('boom');
      }
      const host = document.createElement('div');
      document.body.append(host);
      const root = createRoot(host);
      await act(async () =>
        root.render(
          <RenderFailure part="window" window>
            <Boom />
          </RenderFailure>,
        ),
      );
      const closeButton = host.querySelector<HTMLButtonElement>('.render-failure-close')!;
      expect(closeButton).toBeTruthy();
      await act(async () => closeButton.click());
      expect(closeMock).toHaveBeenCalledTimes(1);
      spy.mockRestore();
      await act(async () => root.unmount());
    },
  );
});
