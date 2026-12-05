import type { Item, Thread } from './types';

const HYPHENATED = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const SIMPLE = /^[0-9a-f]{32}$/i;

/**
 * A device's id as the daemon records it (`simulator::validate_device_id`): an Android id as it
 * is; an iOS UDID written any way a UUID may be (hyphenated, simple, `{braced}` or
 * `urn:uuid:`) hyphenated and upper case. Anything else, upper case.
 */
export function canonicalUdid(udid: string): string {
  if (udid.startsWith('android:')) return udid;
  let id = udid;
  if (SIMPLE.test(id)) {
    id = [id.slice(0, 8), id.slice(8, 12), id.slice(12, 16), id.slice(16, 20), id.slice(20)].join(
      '-',
    );
  } else if (id.length === 38 && id.startsWith('{') && id.endsWith('}')) {
    id = id.slice(1, -1);
  } else if (id.length === 45 && id.slice(0, 9).toLowerCase() === 'urn:uuid:') {
    id = id.slice(9);
  }
  return (HYPHENATED.test(id) ? id : udid).toUpperCase();
}

/** One active running `simulator` tool call on the window's daemon. */
export interface SimulatorActivityEntry {
  udid: string;
  threadId: string;
  action: string;
}

function runningSimulatorCalls(
  items: Item[],
  threads: Thread[],
  self: string,
): SimulatorActivityEntry[] {
  const active: SimulatorActivityEntry[] = [];
  let hosts: Map<string, string | undefined> | undefined;
  for (const item of items) {
    if (item.kind !== 'tool' || item.state !== 'running' || item.tool?.name !== 'simulator') {
      continue;
    }
    hosts ??= new Map(threads.map((thread) => [thread.id, thread.host]));
    if (!hosts.has(item.threadId)) continue;
    const host = hosts.get(item.threadId);
    if (host && host !== self) continue;
    let args = item.tool.arguments;
    if (typeof args === 'string') {
      try {
        args = JSON.parse(args) as unknown;
      } catch {
        continue;
      }
    }
    const action =
      args && typeof args === 'object' ? (args as Record<string, unknown>).action : undefined;
    if (action === 'list') continue;
    const udid =
      args && typeof args === 'object' ? (args as Record<string, unknown>).udid : undefined;
    if (typeof udid === 'string' && udid) {
      active.push({
        udid: canonicalUdid(udid),
        threadId: item.threadId,
        action: typeof action === 'string' && action ? action : 'simulator',
      });
    }
  }
  return active;
}

/**
 * The devices agents of this window's daemon are acting on now: each running `simulator` call
 * of a thread on host `self` (or of a thread that names no host) that names a device, its
 * device's canonical id, one per line in order, so an unchanged set is an unchanged string.
 * `list` names none.
 */
export function agentSimulatorDevices(items: Item[], threads: Thread[], self: string): string {
  const devices = new Set<string>();
  for (const entry of runningSimulatorCalls(items, threads, self)) {
    devices.add(entry.udid);
  }
  return [...devices].sort().join('\n');
}

/**
 * Every running `simulator` call of this window's daemon (`<canonicalUdid>\t<threadId>\t<action>`
 * per line, sorted and deduplicated), kept as a primitive string so `RecordPane` never rerenders
 * when unrelated transcript items stream in.
 */
export function agentSimulatorActivity(items: Item[], threads: Thread[], self: string): string {
  const rows = new Set<string>();
  for (const entry of runningSimulatorCalls(items, threads, self)) {
    rows.add(`${entry.udid}\t${entry.threadId}\t${entry.action}`);
  }
  return [...rows].sort().join('\n');
}

/** Decodes [`agentSimulatorActivity`]'s primitive string into structured entries. */
export function parseSimulatorActivity(encoded?: string): SimulatorActivityEntry[] {
  if (!encoded) return [];
  const entries: SimulatorActivityEntry[] = [];
  for (const line of encoded.split('\n')) {
    if (!line) continue;
    const [udid, threadId, action] = line.split('\t');
    if (udid && threadId) {
      entries.push({ udid, threadId, action: action || 'simulator' });
    }
  }
  return entries;
}
