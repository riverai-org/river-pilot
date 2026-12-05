export type EditorCommands = {
  name: string;
  /** Saves; whether a save ran, rather than finding nothing it could do. */
  save(): boolean;
  /** Synchronously persists any debounced local draft before replacing or unmounting the editor. */
  flushDraft?(): void;
  rename(name: string): Promise<void>;
  /** The tab menu's actions: each `run` reports its own name (`reportButton`). */
  actions: { label: string; disabled?: boolean; run(): void }[];
};
