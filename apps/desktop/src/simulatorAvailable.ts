import { invoke } from '@tauri-apps/api/core';
import { useSyncExternalStore } from 'react';

let available = false;
const listeners = new Set<() => void>();

/**
 * Asks once, at startup, whether this host can run local simulators (Xcode's CoreSimulator on
 * macOS or the Android SDK on macOS/Linux), so a view that renders never waits on or triggers
 * the question.
 */
export function probeSimulators() {
  void invoke<boolean>('simulator_available').then(
    (answer) => {
      available = answer === true;
      for (const listener of listeners) listener();
    },
    () => {},
  );
}

/** Whether the window offers the Simulator view: false until the startup probe says yes. */
export function useSimulatorAvailable(): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => available,
  );
}
