import { Component, type ErrorInfo, type ReactNode } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { hasCustomHeader } from './keys';
import { reloadAfterSaving, reloadNow } from './reload';
import { report } from './report';

/** How many components of the stack a report names, innermost first. */
const STACK_LINES = 8;

/** Where the window keeps an error that took it down, for the next load to report. */
const CARRIED = 'river-pilot-render-failure';

/** The report for an error that stopped `part` rendering: the error, then the components it broke. */
export function failureText(part: string, error: unknown, componentStack?: string | null): string {
  const message = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  const stack = (componentStack ?? '')
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)
    .slice(0, STACK_LINES);
  return [`The ${part} stopped rendering. ${message}`, ...stack].join('\n');
}

/**
 * Reports an error a previous load of the window kept because it took the
 * whole window down before it could be logged on the next load.
 */
export function reportCarriedFailure(storage: Pick<Storage, 'getItem' | 'removeItem'>) {
  let text: string | null;
  try {
    text = storage.getItem(CARRIED);
    if (text !== null) storage.removeItem(CARRIED);
  } catch {
    // Storage refused: the window still starts, without the carried report.
    return;
  }
  if (text !== null) void report(text);
}

interface Props {
  /** What the user calls this part of the window, as the report names it. */
  part: string;
  /** A new value shows the part again after a failure, such as another thread. */
  resetKey?: unknown;
  /** The whole window: its report waits for the next load. */
  window?: boolean;
  /** The class the part's own root has, so the Reload button takes its place in the layout. */
  className?: string;
  children: ReactNode;
}

interface State {
  failed: boolean;
  resetKey: unknown;
  /** Saving drafts before a reload failed: reloading now would discard them. */
  unsaved: boolean;
  reloading: boolean;
}

/**
 * Catches an error that stops one part of the window rendering, so React
 * does not clear the whole window. The part shows a Reload button in its
 * place, and the error and its component stack are reported.
 */
export class RenderFailure extends Component<Props, State> {
  state: State = {
    failed: false,
    resetKey: this.props.resetKey,
    unsaved: false,
    reloading: false,
  };

  static getDerivedStateFromError(): Partial<State> {
    return { failed: true };
  }

  static getDerivedStateFromProps(props: Props, state: State): Partial<State> | null {
    return Object.is(props.resetKey, state.resetKey)
      ? null
      : { failed: false, resetKey: props.resetKey, unsaved: false, reloading: false };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    const text = failureText(this.props.part, error, info.componentStack);
    if (this.props.window) {
      try {
        sessionStorage.setItem(CARRIED, text);
      } catch {
        // Storage refused: React still logs the error to the console.
      }
    }
    void report(text);
  }

  /** Reloads once drafts are saved; a failed save offers to discard them instead. */
  reload = () => {
    this.setState({ reloading: true });
    reloadAfterSaving(reloadNow).catch((error: unknown) => {
      void report(error);
      this.setState({ unsaved: true, reloading: false });
    });
  };

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div
        className={['render-failure', this.props.className].filter(Boolean).join(' ')}
        data-tauri-drag-region={this.props.window ? 'deep' : undefined}
      >
        {this.props.window && hasCustomHeader() && (
          <button
            type="button"
            className="render-failure-close"
            aria-label="Close"
            title="Close"
            data-tauri-drag-region="false"
            onClick={() => {
              void getCurrentWindow().close().catch(report);
            }}
          >
            ×
          </button>
        )}
        <p>The {this.props.part} stopped working.</p>
        {this.state.unsaved ? (
          <>
            <p>River Pilot could not save your drafts, so reloading now would lose them.</p>
            <button
              type="button"
              onClick={() => {
                reloadNow();
              }}
            >
              Reload and discard unsaved drafts
            </button>
          </>
        ) : (
          <button type="button" disabled={this.state.reloading} onClick={this.reload}>
            Reload
          </button>
        )}
      </div>
    );
  }
}
