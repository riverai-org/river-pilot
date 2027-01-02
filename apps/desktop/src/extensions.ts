import { registeredExtensions } from '@river-pilot-extensions';
import type { ComponentType, PointerEvent as ReactPointerEvent, ReactNode } from 'react';
import type { Snapshot, Thread, Warp } from './types';

/** One diagnostic key/value row an extension may display in Settings -> About. */
export interface ExtensionAboutRow {
  label: string;
  value: string;
}

/** One SVG icon defined by a frontend extension. */
export interface ExtensionIcon {
  readonly viewBox: string;
  readonly paths: readonly string[];
}

/** An extra item appended to a thread context menu opened from a theme sidebar view. */
export interface ThemeSidebarExtraAction {
  readonly label: string;
  readonly run: () => void;
}

/** Live admission scope reported by a theme's alternate sidebar view. */
export interface ThemeSidebarScope {
  readonly threads: ReadonlySet<string>;
  readonly warps: ReadonlySet<string>;
  isAdmitted(kind: 'thread' | 'warp', id: string): boolean;
}

/** Props passed to a theme-contributed alternate sidebar view component. */
export interface ThemeSidebarViewProps {
  readonly host: string;
  readonly store: { get(): Snapshot; subscribe(listener: () => void): () => void };
  readonly warp?: Warp;
  readonly warps: Warp[];
  readonly highlightedId?: string;
  readonly current: string;
  readonly isCurrent: () => boolean;
  readonly held: ReadonlyMap<string, ReadonlySet<string>>;
  readonly resolved: ReadonlySet<string>;
  readonly session: number;
  readonly online: boolean;
  readonly fresh: boolean;
  readonly onWarp: (id: string) => void;
  readonly onBack: () => void;
  readonly onClose: () => void;
  readonly onVisit: (id: string, itemId?: string, needId?: string) => void;
  readonly onThreadMenu?: (
    id: string,
    x: number,
    y: number,
    row?: Element,
    extraAction?: ThemeSidebarExtraAction,
  ) => void;
  readonly onWarpMenu?: (id: string, x: number, y: number) => void;
  readonly onCreateInWarp?: (warpId: string) => Promise<unknown>;
  readonly onScopeChange?: (scope: ThemeSidebarScope | null) => void;
}

/** Props passed to an optional custom sidebar splitter contributed by a theme sidebar view. */
export interface ThemeSidebarDividerProps {
  readonly minimum: number;
  readonly chatMinimum: number;
  readonly mirror: boolean;
  readonly resize: (event: ReactPointerEvent<HTMLDivElement>) => void;
  readonly onWidth: (width: number) => void;
}

/** Lazy alternate sidebar view contributed by a theme when selected. */
export interface ThemeSidebarExtension {
  readonly id: string;
  readonly label: string;
  readonly title: string;
  readonly openAriaLabel: string;
  readonly closeAriaLabel: string;
  readonly openTitle: string;
  readonly closeTitle: string;
  readonly closeButtonLabel: string;
  readonly openingMessage: string;
  readonly defaultWidth?: number;
  readonly minWidth?: number;
  /** Optional synchronous revision counter used to guard context-menu actions against same-batch revocations. */
  readonly scopeRevision?: () => number;
  readonly Panel: ComponentType<ThemeSidebarViewProps>;
  readonly Divider?: ComponentType<ThemeSidebarDividerProps>;
}

/** A theme available in this build. Preview and selection share the same lifecycle. */
export interface ThemePalette {
  readonly id: string;
  readonly name: string;
  readonly about: string;
  readonly glass: boolean;
  /** Locks the window to one light/dark mode regardless of OS or app preference. */
  readonly forcedMode?: 'light' | 'dark';
  readonly wear?: (active: boolean) => void;
  /** Extra SVG content for the theme's miniature. */
  readonly swatch?: ReactNode;
  readonly StatusControl?: ComponentType;
  /** Optional lazy alternate sidebar view activated when this theme is chosen. */
  readonly sidebarView?: ThemeSidebarExtension;
}

/** One extension-owned boolean thread flag rendered as a badge and toggle. */
export interface ExtensionThreadFlag {
  readonly id: string;
  readonly label: string;
  readonly toggleOnLabel: string;
  readonly toggleOffLabel: string;
  readonly tooltip: string;
  readonly newThreadLabel: string;
  readonly requiredCapability?: string;
  readonly icon: ExtensionIcon;
}

/** One extension-provided read-only badge rendered on a thread. */
export interface ExtensionThreadBadge {
  readonly id: string;
  readonly label: string;
  readonly tooltip: string;
  readonly icon: ExtensionIcon;
}

export type ThreadBadgeInput = Pick<Thread, 'id' | 'title'> & Partial<Thread>;

/** Non-sensitive module metadata reported by the daemon. */
export interface ExtensionModuleInfo {
  id: string;
  label: string;
  version: string;
  badge?: string;
  capabilities?: string[];
}

/** Combined flavor + module metadata reported by the daemon. */
export interface ExtensionMetadata {
  flavor: {
    id: string;
    productName: string;
    badge?: string;
  };
  modules: ExtensionModuleInfo[];
}

export interface ExtensionSettingsPageProps {
  readonly threads: readonly Thread[];
  readonly warps: readonly Warp[];
  fail(error: unknown): void;
}
export interface ExtensionSettingsPage {
  readonly id: string;
  readonly label: string;
  readonly load: () => Promise<{
    readonly default: ComponentType<ExtensionSettingsPageProps>;
    readonly watchVisible?: (sharedClient: boolean, set: (on: boolean) => void) => () => void;
  }>;
}

/**
 * Frontend extension contract for pluggable downstream modules.
 *
 * Open-source River Pilot binds `@river-pilot-extensions` to `extensionsDefault.ts`
 * (an empty list). Downstream builds point `RIVER_PILOT_FRONTEND_EXTENSION` at
 * their extension entrypoint when building Vite bundles. An optional sibling
 * `palettes.tsx` exports `registeredPalettes` for the desktop window only.
 */
export interface FrontendExtension {
  readonly id: string;
  readonly label: string;
  readonly badge?: string;
  readonly urlScheme?: string;
  readonly aboutRows?: () => ExtensionAboutRow[];
  /** Preference keys to keep when clearing history, but not on full reset. */
  readonly keptStorage?: readonly string[];
  /** Fixed per-history keys cleared when deleting local history. */
  readonly historyStorage?: readonly string[];
  readonly threadFlags?: readonly ExtensionThreadFlag[];
  readonly threadBadges?: (thread: ThreadBadgeInput) => readonly ExtensionThreadBadge[];
  readonly settingsPages?: readonly ExtensionSettingsPage[];
}

export function getFrontendExtensions(): readonly FrontendExtension[] {
  return registeredExtensions;
}

export function getExtensionBadge(): string | undefined {
  for (const ext of registeredExtensions) {
    if (ext.badge) return ext.badge;
  }
  return undefined;
}

export function getUrlScheme(): string {
  for (const ext of registeredExtensions) {
    if (ext.urlScheme) return ext.urlScheme;
  }
  return 'river-pilot';
}

export function getExtensionThreadFlags(): readonly ExtensionThreadFlag[] {
  const flags: ExtensionThreadFlag[] = [];
  for (const ext of registeredExtensions) {
    if (ext.threadFlags) flags.push(...ext.threadFlags);
  }
  return flags;
}

export function activeThreadFlags(flags?: readonly string[]): readonly ExtensionThreadFlag[] {
  if (!flags?.length) return [];
  const active = new Set(flags);
  return getExtensionThreadFlags().filter((flag) => active.has(flag.id));
}

export function pendingThreadFlagTooltip(flag: ExtensionThreadFlag): string {
  return `Applying ${flag.label.toLowerCase()} · waiting for confirmation`;
}

export function activeThreadBadges(
  thread: ThreadBadgeInput | null | undefined,
): readonly ExtensionThreadBadge[] {
  if (!thread) return [];
  const badges: ExtensionThreadBadge[] = [];
  for (const ext of registeredExtensions) {
    if (ext.threadBadges) badges.push(...ext.threadBadges(thread));
  }
  return badges;
}

export function hasExtensionCapability(
  metadata: ExtensionMetadata | null | undefined,
  capability: string | undefined,
): boolean {
  if (!capability) return true;
  return Boolean(metadata?.modules.some((module) => module.capabilities?.includes(capability)));
}
