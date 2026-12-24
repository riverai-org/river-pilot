import { emit } from '@tauri-apps/api/event';
import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import type { Batch } from '../rows';
import type { Action, Thread } from '../types';
import type { Scene } from './scenes';

/** What a scene left unanswered, by command, so a gap in the fixtures shows up as a list. */
export interface LabReport {
  unanswered: Map<string, number>;
}

/**
 * Commands the window sends to tell the host something, and reads nothing
 * back from. The lab accepts them and does nothing.
 */
const accepted = new Set([
  'act',
  'attach_badge',
  'attach_resumed',
  'compose_discard_draft',
  'compose_dismiss',
  'compose_dismiss_answer',
  'compose_save_draft',
  'execute_edit_command',
  'frontend_loaded',
  'open_themes_folder',
  'reconnect_now',
  'release_restart',
  'reload_window',
  'set_placement_undo',
  'set_dock_icon',
  'set_edge_to_edge_full_screen',
  'set_frame_keys_ready',
  'set_menu_keys',
  'set_thread_menu',
  'set_tray_state',
  'set_window_corner_radius',
  'tail_from',
  'unwatch_document',
  'usage_reset',
  'usage_track',
  'watch_document',
  'workflow bind',
  'workflow dismiss_question',
  'workflow dismiss_setup',
  'workflow import',
  'workflow refresh_prs',
  'workflow retry_setup',
  'workflow set_thread_instructions',
  'workflow sleep_thread',
  'workflow update_plan',
  'workflow wake_thread',
]);

/**
 * Moves a thread as the host does, so a drag in the lab stays where it is
 * dropped: the family goes before the thread at `position` among the others
 * of its placement, and the placement's positions are handed out again in
 * order. Returns the rows that changed.
 */
export function moveRows(rows: Batch, action: Extract<Action, { action: 'move_thread' }>): Batch {
  const threads = rows.entries
    .filter((entry) => entry.tbl === 'threads' && entry.row)
    .map((entry) => entry.row!.body as Thread)
    .sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
  const root = threads.find((thread) => thread.id === action.id);
  if (!root) return { ...rows, entries: [] };
  const family = new Set([root.id]);
  for (let grew = true; grew;) {
    grew = false;
    for (const thread of threads)
      if (thread.parent && family.has(thread.parent) && !family.has(thread.id)) {
        family.add(thread.id);
        grew = true;
      }
  }
  const placed = threads.filter((thread) => thread.placement === root.placement);
  const rest = placed.filter((thread) => !family.has(thread.id));
  const moving = placed.filter((thread) => family.has(thread.id));
  const order = [...rest.slice(0, action.position), ...moving, ...rest.slice(action.position)];
  const slots = placed.map((thread) => thread.position);
  const changed = order.flatMap((thread, index) => {
    const warp = thread.id === root.id ? action.warp : thread.warp;
    return thread.position === slots[index] && thread.warp === warp
      ? []
      : [{ ...thread, position: slots[index], warp }];
  });
  const entries = changed.map((thread, index) => ({
    seq: rows.through + index + 1,
    tbl: 'threads',
    key: thread.id,
    thread: thread.id,
    row: { id: thread.id, body: thread },
  }));
  return { ...rows, entries, through: rows.through + entries.length };
}

/** A recorded failure: the host threw this, and the lab throws it again. */
function replay(answer: unknown, asked?: Record<string, unknown>): unknown {
  // A scene may work an answer out from what was asked, as for a window of time.
  if (typeof answer === 'function') return replay((answer as (a: unknown) => unknown)(asked));
  if (answer && typeof answer === 'object' && '__error' in answer)
    throw new Error(String(answer.__error));
  return answer;
}

/**
 * Answers the window's calls from a scene, in place of the daemon. Plugin
 * calls (window, dialog, opener, clipboard) succeed and do nothing; events
 * work in-process, so the lab can emit what a host would.
 */
export function installHost(scene: Scene): LabReport {
  const report: LabReport = { unanswered: new Map() };
  const slow = Number(new URLSearchParams(location.search).get('slow')) || 0;
  const miss = (command: string) => {
    report.unanswered.set(command, (report.unanswered.get(command) ?? 0) + 1);
    console.warn(`lab: no answer for ${command}`);
    return null;
  };
  // The thread rows as the lab's host holds them, moved by the window's drags.
  let held = scene.commands.rows as Batch | undefined;
  mockWindows('main');
  mockIPC(
    (command, payload) => {
      const args =
        payload && typeof payload === 'object' && !Array.isArray(payload)
          ? (payload as Record<string, unknown>)
          : {};
      // A browser tab has no desktop behind it, so the chrome stays solid here.
      if (command === 'plugin:window|set_effects') throw new Error('No window effects in the lab');
      if (command.startsWith('plugin:')) return null;
      if (command === 'backend') {
        const method = String(args.method);
        const params = (args.params ?? {}) as Record<string, unknown>;
        const perThread = scene.threads[String(params.threadId)];
        if (perThread && method in perThread) return replay(perThread[method], params);
        return method in scene.backend
          ? replay(scene.backend[method], params)
          : miss(`backend ${method}`);
      }
      if (command === 'workflow') {
        // Reads are in the scene, a thread's under its id and the rest under ''.
        const perThread = scene.threads[String(args.threadId ?? '')];
        const operation = String(args.operation);
        const answer = () => {
          if (perThread && operation in perThread)
            return replay(perThread[operation], (args.input ?? {}) as Record<string, unknown>);
          if (operation === 'share_list') return { shares: [] };
          return accepted.has(`workflow ${operation}`) ? null : miss(`workflow ${operation}`);
        };
        // `&slow=1500` holds session imports that long, to watch them search and bring over.
        if (slow && (operation === 'import_candidates' || operation === 'import'))
          return new Promise((resolve) => setTimeout(resolve, slow)).then(answer);
        return answer();
      }
      if (command === 'transcript_page') {
        const threadId = String(args.threadId);
        return scene.transcripts[threadId] ?? { threadId, items: [], related: [], before: null };
      }
      const action = command === 'act' ? (args.action as Action | undefined) : undefined;
      if (
        action?.action === 'set_config' &&
        typeof action.patch === 'object' &&
        action.patch !== null &&
        'defaultWorkspace' in action.patch &&
        'prepare_default_workspace' in scene.commands
      ) {
        const { config } = scene.commands.snapshot as { config: object };
        void emit('river-pilot-config', { ...config, ...action.patch });
        return null;
      }
      if (held && action?.action === 'move_thread') {
        const moved = moveRows(held, action);
        const latest = new Map(moved.entries.map((entry) => [entry.key, entry]));
        held = {
          ...held,
          through: moved.through,
          entries: held.entries.map((entry) =>
            entry.tbl === 'threads' ? (latest.get(entry.key) ?? entry) : entry,
          ),
        };
        void emit('river-pilot-rows', moved);
        return null;
      }
      if (command in scene.commands) return replay(scene.commands[command], args);
      return accepted.has(command) ? null : miss(command);
    },
    { shouldMockEvents: true },
  );
  return report;
}
