// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { openFileDialog } from '../src/fileDialog';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));

const originalPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform');

function setPlatform(value: string) {
  Object.defineProperty(navigator, 'platform', {
    configurable: true,
    value,
  });
}

afterEach(() => {
  vi.resetAllMocks();
  delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  if (originalPlatform) {
    Object.defineProperty(navigator, 'platform', originalPlatform);
  }
});

describe('openFileDialog', () => {
  it('routes Linux Tauri sessions through the host pick_path portal command', async () => {
    setPlatform('Linux aarch64');
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    vi.mocked(invoke).mockResolvedValueOnce('/home/user/repo');

    const result = await openFileDialog({
      directory: true,
      multiple: false,
      defaultPath: '/home/user',
      title: 'Choose workspace',
    });

    expect(result).toBe('/home/user/repo');
    expect(invoke).toHaveBeenCalledWith('pick_path', {
      options: {
        directory: true,
        multiple: false,
        defaultPath: '/home/user',
        title: 'Choose workspace',
      },
    });
    expect(open).not.toHaveBeenCalled();
  });

  it('delegates to @tauri-apps/plugin-dialog on macOS and Windows', async () => {
    setPlatform('MacIntel');
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    vi.mocked(open).mockResolvedValueOnce('/Users/alex/file.txt');

    const result = await openFileDialog({ multiple: false, title: 'Open file' });

    expect(result).toBe('/Users/alex/file.txt');
    expect(open).toHaveBeenCalledWith({ multiple: false, title: 'Open file' });
    expect(invoke).not.toHaveBeenCalled();
  });

  it('delegates to @tauri-apps/plugin-dialog outside Tauri', async () => {
    setPlatform('Linux x86_64');
    vi.mocked(open).mockResolvedValueOnce('/tmp/sample.txt');

    const result = await openFileDialog({ multiple: false });

    expect(result).toBe('/tmp/sample.txt');
    expect(open).toHaveBeenCalledWith({ multiple: false });
    expect(invoke).not.toHaveBeenCalled();
  });
});
