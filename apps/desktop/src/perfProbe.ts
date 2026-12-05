import { listen } from '@tauri-apps/api/event';

export interface PerfWindow {
  seconds: number;
  frames: number;
  p50: number;
  p95: number;
  max: number;
  longFramesPerMinute: number;
  events: Record<string, { perSecond: number; kbPerSecond: number }>;
}

const EVENTS = [
  'river-pilot-rows',
  'river-pilot-event',
  'river-pilot-activity',
  'river-pilot-live',
  'river-pilot-needs-human',
  'river-pilot-repo-urls',
];
const LONG_FRAME_MS = 50;

/// Logs frame-time percentiles and backend event rates every `seconds` as
/// `river-pilot-perf` console lines and keeps them in `window.riverPilotPerf`. Off
/// unless `localStorage['river-pilot-perf']` is `'1'`.
export function startPerfProbe(seconds = 10) {
  if (localStorage.getItem('river-pilot-perf') !== '1') return;
  const history: PerfWindow[] = [];
  (window as unknown as { riverPilotPerf: PerfWindow[] }).riverPilotPerf = history;
  let frames: number[] = [];
  let counts: Record<string, { count: number; bytes: number }> = {};
  let last = performance.now();
  const frame = (now: number) => {
    frames.push(now - last);
    last = now;
    requestAnimationFrame(frame);
  };
  requestAnimationFrame(frame);
  for (const name of EVENTS)
    void listen(name, ({ payload }) => {
      const entry = (counts[name] ??= { count: 0, bytes: 0 });
      entry.count++;
      entry.bytes += JSON.stringify(payload ?? null).length;
    });
  setInterval(() => {
    const sorted = frames.sort((a, b) => a - b);
    const at = (p: number) => sorted[Math.round((sorted.length - 1) * p)] ?? 0;
    const window: PerfWindow = {
      seconds,
      frames: sorted.length,
      p50: at(0.5),
      p95: at(0.95),
      max: at(1),
      longFramesPerMinute: (sorted.filter((ms) => ms > LONG_FRAME_MS).length * 60) / seconds,
      events: Object.fromEntries(
        Object.entries(counts).map(([name, { count, bytes }]) => [
          name,
          { perSecond: count / seconds, kbPerSecond: bytes / seconds / 1000 },
        ]),
      ),
    };
    history.push(window);
    console.info('river-pilot-perf', JSON.stringify(window));
    frames = [];
    counts = {};
  }, seconds * 1000);
}
