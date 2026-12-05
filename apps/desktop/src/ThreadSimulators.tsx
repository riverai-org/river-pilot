import { invoke } from '@tauri-apps/api/core';
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { canonicalUdid, parseSimulatorActivity } from './simulatorActivity';
import type { DeviceOwnership, SimDevice } from './SimulatorPane';

/** Dispatched on `window` whenever the Simulator pane boots, releases, or shuts down a device. */
export const SIMULATORS_CHANGED_EVENT = 'river-pilot-simulators-changed';

export interface ThreadSimItem {
  udid: string;
  name: string;
  platform: 'iOS' | 'Android';
  activeAction?: string;
}

const SimContext = createContext<{
  threads: Map<string, ThreadSimItem[]>;
  open(threadId: string): void;
} | null>(null);

const subscribeVisible = (changed: () => void) => {
  document.addEventListener('visibilitychange', changed);
  return () => document.removeEventListener('visibilitychange', changed);
};

const POLL_MS = 10_000;
const isRunningState = (state: string) => state === 'Booted' || state === 'Booting';

export function SidebarSimulators({
  agentActivity,
  openSimulator,
  children,
}: {
  agentActivity?: string;
  openSimulator(threadId: string): void;
  children: ReactNode;
}) {
  const visible = useSyncExternalStore(
    subscribeVisible,
    () => document.visibilityState === 'visible',
  );
  const [devices, setDevices] = useState<SimDevice[]>([]);
  const [owners, setOwners] = useState<Record<string, DeviceOwnership>>({});
  const [localDaemon, setLocalDaemon] = useState(false);
  const sigRef = useRef('');

  const activityRef = useRef(agentActivity ?? '');
  useEffect(() => {
    activityRef.current = agentActivity ?? '';
  }, [agentActivity]);

  const refresh = useCallback(async () => {
    try {
      const local = await invoke<boolean>('simulator_is_local_daemon');
      if (local !== true) {
        if (sigRef.current !== '') {
          sigRef.current = '';
          setLocalDaemon(false);
          setDevices([]);
          setOwners({});
        }
        return;
      }
      // Query `simulator_owners` first (fast in-memory AtomicBool check on the daemon): when no
      // thread leases any simulator and no agent simulator tool call is running, skip `simctl` /
      // `adb` (`simulator_devices`) altogether!
      const ownerMap = await invoke<Record<string, DeviceOwnership> | null>(
        'simulator_owners',
      ).catch(() => null);
      const resolvedOwners = ownerMap ?? {};
      const anyOwnedThreads = Object.values(resolvedOwners).some(
        (entry) => (entry.threadOwners?.length ?? 0) > 0,
      );
      if (!anyOwnedThreads && !activityRef.current.trim()) {
        const emptySig = JSON.stringify({ d: [], o: {} });
        if (sigRef.current !== emptySig) {
          sigRef.current = emptySig;
          setLocalDaemon(true);
          setDevices([]);
          setOwners({});
        }
        return;
      }
      const listed = await invoke<SimDevice[]>('simulator_devices').catch(() => [] as SimDevice[]);
      const running = (listed ?? []).filter((entry) => isRunningState(entry.state));
      const nextSig = JSON.stringify({
        d: running.map((entry) => [entry.udid, entry.name, entry.state]),
        o: resolvedOwners,
      });
      if (sigRef.current === nextSig) return;
      sigRef.current = nextSig;
      setLocalDaemon(true);
      setDevices(running);
      setOwners(resolvedOwners);
    } catch {
      if (sigRef.current !== '') {
        sigRef.current = '';
        setLocalDaemon(false);
        setDevices([]);
        setOwners({});
      }
    }
  }, []);

  useEffect(() => {
    if (!visible) return;
    const kick = () => {
      void refresh();
    };
    const initial = setTimeout(kick, 0);
    const timer = setInterval(kick, POLL_MS);
    window.addEventListener(SIMULATORS_CHANGED_EVENT, kick);
    return () => {
      clearTimeout(initial);
      clearInterval(timer);
      window.removeEventListener(SIMULATORS_CHANGED_EVENT, kick);
    };
  }, [visible, refresh]);

  // Re-query immediately whenever an agent simulator tool call starts or finishes.
  const prevActivity = useRef(agentActivity ?? '');
  useEffect(() => {
    const next = agentActivity ?? '';
    if (prevActivity.current === next) return;
    prevActivity.current = next;
    if (!visible) return;
    const immediate = setTimeout(() => void refresh(), 0);
    return () => clearTimeout(immediate);
  }, [agentActivity, visible, refresh]);

  const threads = useMemo(() => {
    const result = new Map<string, ThreadSimItem[]>();
    if (!localDaemon || devices.length === 0) return result;
    const calls = parseSimulatorActivity(agentActivity);
    const callsByUdid = new Map<string, typeof calls>();
    for (const entry of calls) {
      const list = callsByUdid.get(entry.udid);
      if (list) list.push(entry);
      else callsByUdid.set(entry.udid, [entry]);
    }
    const pushForThread = (threadId: string, item: ThreadSimItem) => {
      const list = result.get(threadId);
      if (list) {
        const existing = list.find((entry) => entry.udid === item.udid);
        if (existing) {
          if (item.activeAction && !existing.activeAction) {
            existing.activeAction = item.activeAction;
          }
          return;
        }
        list.push(item);
      } else {
        result.set(threadId, [item]);
      }
    };
    for (const device of devices) {
      const key = canonicalUdid(device.udid);
      const platform: 'iOS' | 'Android' = device.udid.startsWith('android:') ? 'Android' : 'iOS';
      const activeCalls = callsByUdid.get(key) ?? [];
      const ownerRecord = owners[key];
      const ownerIds = ownerRecord?.threadOwners ?? [];
      for (const ownerId of ownerIds) {
        const ownActive =
          activeCalls.find((call) => call.threadId === ownerId)?.action ??
          (ownerIds.length === 1 ? activeCalls[0]?.action : undefined) ??
          (ownerRecord?.activeThreadId === ownerId ? 'running' : undefined);
        pushForThread(ownerId, {
          udid: device.udid,
          name: device.name,
          platform,
          activeAction: ownActive,
        });
      }
      for (const call of activeCalls) {
        pushForThread(call.threadId, {
          udid: device.udid,
          name: device.name,
          platform,
          activeAction: call.action,
        });
      }
    }
    return result;
  }, [localDaemon, devices, owners, agentActivity]);

  const open = useCallback(
    (id: string) => {
      openSimulator(id);
    },
    [openSimulator],
  );

  const value = useMemo(() => ({ threads, open }), [threads, open]);
  return <SimContext value={value}>{children}</SimContext>;
}

export function ThreadSimulators({ threadId }: { threadId: string }) {
  const context = useContext(SimContext);
  const sims = context?.threads.get(threadId);
  if (!context || !sims?.length) return null;
  const active = sims.some((sim) => Boolean(sim.activeAction));
  const tone = active ? 'active' : 'running';
  const summary =
    sims.length === 1
      ? sims[0].activeAction
        ? `${sims[0].name} · Using now (${sims[0].activeAction}) · Open Simulator`
        : `${sims[0].name} (${sims[0].platform}) · Open Simulator`
      : `${sims.length} running simulators · ${sims.map((sim) => sim.name).join(', ')} · Open Simulator`;
  return (
    <div
      className="thread-sims"
      role="group"
      aria-label="Running simulators"
      onContextMenu={(event) => event.stopPropagation()}
    >
      <button
        type="button"
        className="thread-sim-button"
        aria-label={summary}
        data-tooltip={summary}
        onClick={() => context.open(threadId)}
      >
        <SimIcon tone={tone} count={sims.length} />
      </button>
    </div>
  );
}

export function SimIcon({ tone, count = 1 }: { tone: 'running' | 'active'; count?: number }) {
  return (
    <span className={`thread-sim-icon ${tone}`}>
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true" fill="none">
        <rect x="3.5" y="1" width="9" height="14" rx="2" stroke="currentColor" strokeWidth="1.4" />
        <path d="M6.5 12.5h3" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
      </svg>
      <span className="thread-sim-dot" aria-hidden="true" />
      {count > 1 && (
        <span className="thread-sim-count" aria-hidden="true">
          {count > 99 ? '99+' : count}
        </span>
      )}
    </span>
  );
}
