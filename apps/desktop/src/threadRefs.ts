/**
 * Where each call the window makes to its host names a thread: the
 * registry `hostInvoke` reads (`provisional.ts`), so that nothing naming a
 * thread its host has not confirmed is sent. Only these fields are read,
 * never free text: a message whose prompt holds a thread's id is sent.
 *
 * A path is a call's argument fields, dotted, with `[]` after a list each of
 * whose strings names a thread.
 *
 * `enforced` entries are the fields the host's types mark as threads
 * (`crates/core/src/thread_refs.rs`: `Action`, `TurnsArgs`, and the desktop
 * app's compose `Message` and `AnswerMessage`). `river-pilot`'s Rust test writes
 * them to `threadRefs.json`, and `tests/thread-refs.test.ts`
 * fails when this registry differs from it, either way. The rest are kept
 * by hand: `transcript_page` and `transcript_range` take their thread as a bare command parameter,
 * and workflow operations and backend methods read their input untyped, so
 * nothing checks these against the host.
 */
export interface ThreadReferences {
  /** The field whose value picks the entry of `paths`; none for one entry, keyed `''`. */
  by?: string;
  /** The paths of each kind of call; `*` for every kind without an entry of its own. */
  paths: Readonly<Record<string, readonly string[]>>;
  enforced: boolean;
}

export const THREAD_REFERENCES: Readonly<Record<string, ThreadReferences>> = {
  act: {
    by: 'action.action',
    enforced: true,
    paths: {
      approve: ['action.id'],
      assign_warp: ['action.id'],
      cancel_tool: ['action.id'],
      close_thread: ['action.id'],
      complete_need: ['action.id'],
      create_warp: ['action.threads[]'],
      delete_queued: ['action.id'],
      delete_thread: ['action.id'],
      dismiss_alert: ['action.id'],
      dismiss_error: ['action.id'],
      dismiss_need: ['action.id'],
      edit_queued: ['action.id'],
      finish_delegation: ['action.id'],
      fork_thread: ['action.id'],
      fork_to_host: ['action.id'],
      kill_request: ['action.id'],
      kill_thread: ['action.id'],
      kill_thread_and_tools: ['action.id'],
      make_independent: ['action.id'],
      memory: ['action.op.sourceThread', 'action.op.thread'],
      move_thread: ['action.id'],
      move_warp: ['action.before'],
      open_document: ['action.id'],
      place_with_undo: ['action.id'],
      report_error: ['action.id'],
      restore_need: ['action.id'],
      resume: ['action.id'],
      revoke_grant: ['action.id'],
      save_draft: ['action.id'],
      select_thread: ['action.id'],
      send: ['action.id'],
      send_queued: ['action.id'],
      set_delegate: ['action.id'],
      set_flag: ['action.id'],
      set_hold: ['action.id'],
      set_instructions: ['action.id'],
      set_model: ['action.id'],
      set_parent: ['action.id', 'action.parent'],
      set_persistent: ['action.id'],
      set_placement: ['action.id'],
      set_reports_to: ['action.id', 'action.thread'],
      set_scratchpad: ['action.id'],
      set_title: ['action.id'],
      set_unread: ['action.id'],
      set_waiting: ['action.id', 'action.thread'],
      stop: ['action.id'],
      undo_placement: ['action.id'],
    },
  },
  pull: { by: 'call', enforced: true, paths: { turns: ['args.threadId', 'args.threadIds[]'] } },
  compose_send: { enforced: true, paths: { '': ['message.threadId'] } },
  compose_answer: { enforced: true, paths: { '': ['answer.threadId'] } },
  transcript_page: { enforced: false, paths: { '': ['threadId'] } },
  transcript_range: { enforced: false, paths: { '': ['threadId'] } },
  workflow: {
    by: 'operation',
    enforced: false,
    paths: {
      // `crates/core/src/workflow.rs`: every operation is about `threadId`.
      '*': ['threadId'],
      // A create is how the host hears of its own `threadId`; the thread it
      // is made from must be one the host has.
      create: ['input.creator', 'input.fromThread', 'input.projectOf'],
      set_brief_states: ['threadId', 'input.updates[].threadId'],
    },
  },
  backend: {
    by: 'method',
    enforced: false,
    // `crates/core/src/session.rs` and `daily.rs`.
    paths: {
      context: ['params.threadId'],
      daily_moments: ['params.thread'],
      history: ['params.threadId'],
      request_outcomes: ['params.threadId'],
      request_status: ['params.threadId'],
      thread_host: ['params.threadId'],
      tool_output: ['params.threadId'],
    },
  },
};

/** The paths of `command`'s arguments `args` that name threads, per `THREAD_REFERENCES`. */
export function threadReferences(command: string, args: unknown): readonly string[] {
  if (!Object.hasOwn(THREAD_REFERENCES, command)) return [];
  const entry = THREAD_REFERENCES[command];
  const key = entry.by === undefined ? '' : valuesAt(args, entry.by, true)[0];
  return (
    (typeof key === 'string' && Object.hasOwn(entry.paths, key) && entry.paths[key]) ||
    (Object.hasOwn(entry.paths, '*') ? entry.paths['*'] : [])
  );
}

/**
 * The strings at `path` in `value`. With `any`, the value there whatever it
 * is, as the key of a kind of call.
 */
export function valuesAt(value: unknown, path: string, any = false): string[] {
  let current: unknown[] = [value];
  for (const field of path.split('.')) {
    const list = field.endsWith('[]');
    const name = list ? field.slice(0, -2) : field;
    current = current.flatMap((each) => {
      if (typeof each !== 'object' || each === null) return [];
      if (!Object.hasOwn(each, name)) return [];
      const next = (each as Record<string, unknown>)[name];
      return list ? (Array.isArray(next) ? next : []) : [next];
    });
  }
  return current.filter(
    (each): each is string => typeof each === 'string' || (any && each != null),
  ) as string[];
}
