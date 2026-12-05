import capabilities from './windowCapabilities.json';

/**
 * What this window's own code does that its daemon tailors its answers to.
 * The window's hello names each (`src-tauri/src/hub.rs` reads the same
 * file), and the code that does it asks here, so the window says it does
 * something exactly when it does.
 */
export function windowDoes(capability: 'parks_may_have_run'): boolean {
  return capabilities.includes(capability);
}
