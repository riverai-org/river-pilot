import { afterEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { clearDebugErrors, debugErrors, report, reportUnscoped } from '../src/report';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

afterEach(() => {
  vi.clearAllMocks();
  clearDebugErrors();
});

describe('report', () => {
  it('sends an error on a thread to its agent without logging to debug', async () => {
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    vi.mocked(invoke).mockResolvedValue({ sent: true });
    await report(new Error('opening document a.md: no such file'), 't1');
    expect(invoke).toHaveBeenCalledWith('act', {
      action: { action: 'report_error', id: 't1', error: 'opening document a.md: no such file' },
    });
    expect(debugErrors()).toEqual([]);
    expect(debug).not.toHaveBeenCalled();
    debug.mockRestore();
  });

  it('logs the error to debug when the agent did not take it', async () => {
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    vi.mocked(invoke).mockRejectedValue(new Error('Recipient t1 is retired'));
    await report('boom', 't1');
    expect(debugErrors()).toEqual(['boom']);
    expect(debug).toHaveBeenCalledWith('[river-pilot]', 'boom');
    debug.mockRestore();
  });

  it('logs an error with no thread to debug without calling the host', async () => {
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    await report('Loading thread edit totals failed');
    expect(invoke).not.toHaveBeenCalled();
    expect(debugErrors()).toEqual(['Loading thread edit totals failed']);
    expect(debug).toHaveBeenCalledWith('[river-pilot]', 'Loading thread edit totals failed');
    debug.mockRestore();
  });

  it('never reports a dead link', async () => {
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    await report('[link] Not connected to vm', 't1');
    reportUnscoped('[link] Not connected to vm');
    expect(invoke).not.toHaveBeenCalled();
    expect(debugErrors()).toEqual([]);
    expect(debug).not.toHaveBeenCalled();
    debug.mockRestore();
  });
});
