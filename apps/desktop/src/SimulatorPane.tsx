import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { report } from './report';
import {
  canonicalUdid,
  parseSimulatorActivity,
  type SimulatorActivityEntry,
} from './simulatorActivity';
import { SIMULATORS_CHANGED_EVENT } from './ThreadSimulators';
import type { Thread, Warp } from './types';
import './simulator.css';

/** A foldable's hinge, in degrees: iPhone Duo, or an Android foldable virtual device. */
export interface SimFoldable {
  minAngle: number;
  maxAngle: number;
  /** The angle this host last folded it to, while it is booted. */
  angle?: number | null;
}

/** A simulator as `simulator_devices` lists it. */
export interface SimDevice {
  udid: string;
  name: string;
  runtime: string;
  state: string;
  screen?: SimScreen | null;
  /** Seconds since a booted device started. */
  uptimeSecs?: number | null;
  foldable?: SimFoldable | null;
}

/** A booted device's screen, in pixels and points. */
export interface SimScreen {
  widthPx: number;
  heightPx: number;
  scale: number;
  widthPt: number;
  heightPt: number;
  /** The display's corner radius in points, when Xcode describes the device's chrome. */
  cornerRadiusPt?: number | null;
}

export type IsolationMode = 'isolated' | 'shared';

/** Snapshot of daemon-owned simulator agent consent and thread-isolation state for one device. */
export interface ConsentState {
  agentToolsEnabled: boolean;
  deviceAllowed: boolean;
  isolationMode?: IsolationMode;
  deviceIsolated?: boolean;
  deviceSharedOverride?: boolean;
}

/** Live ownership record for one canonical device ID, from `simulator_owners`. */
export interface DeviceOwnership {
  threadOwners: string[];
  bootedByPilot: boolean;
  /** Set when an agent call or active turn is currently using this simulator (`in_use`). */
  activeThreadId?: string | null;
}

type Slot = 'primary' | 'secondary';

type Input =
  | { kind: 'touch'; phase: 'down' | 'move' | 'up'; x: number; y: number }
  | { kind: 'text'; text: string }
  | { kind: 'key'; key: string }
  | { kind: 'button'; button: 'home' | 'lock' | 'back' | 'volumeUp' | 'volumeDown' };

type FoldPose = 'closed' | 'half_open' | 'open';

/** Each pose's hinge angle, as the host folds to it. */
const POSE_ANGLES: Record<FoldPose, number> = { closed: 0, half_open: 110, open: 180 };
const POSE_LABELS: Record<FoldPose, string> = {
  closed: 'Closed',
  half_open: 'Half open',
  open: 'Open',
};

/**
 * The pose a hinge angle shows as, aligned with iPhone Duo SpringBoard's posture bands:
 * closed 0°–36° (0.00–0.20), partiallyOpen 36°–174.6° (0.20–0.97), openFlat 174.6°–180°.
 */
export function poseOf(angle: number): FoldPose {
  return angle <= 36 ? 'closed' : angle >= 175 ? 'open' : 'half_open';
}

/** Fixed stream settings: 30 fps at full device resolution (bounded to 960px in side-by-side). */
const STREAM_FPS = 30;
const STREAM_MAX_WIDTH: number | null = null;
const SIDE_BY_SIDE_MAX_WIDTH = 960;

/** How long the pane says where a screenshot went. */
const SAVED_NOTICE_MS = 2500;

/** Keys the pane passes to the device as keys, not text. */
const KEYS: Record<string, string> = {
  Enter: 'return',
  Backspace: 'delete',
  Escape: 'escape',
  Tab: 'tab',
  ArrowLeft: 'left',
  ArrowRight: 'right',
  ArrowUp: 'up',
  ArrowDown: 'down',
};

const booted = (device: SimDevice) => device.state === 'Booted';
const isAndroidDevice = (device: SimDevice) => device.udid.startsWith('android:');
const platformName = (device: SimDevice) => (isAndroidDevice(device) ? 'Android' : 'iOS');

/** Orders simulators with booted ("on") devices first, keeping each group's relative order. */
export function orderDevices(devices: SimDevice[]): SimDevice[] {
  return [...devices].sort((a, b) => Number(booted(b)) - Number(booted(a)));
}

/**
 * The device to show: the one booted last, which is the one an agent or the user just started,
 * else an iPhone or Pixel, else any.
 */
export function firstDevice(devices: SimDevice[]): SimDevice | undefined {
  const newest = devices
    .filter(booted)
    .sort((a, b) => (a.uptimeSecs ?? Infinity) - (b.uptimeSecs ?? Infinity))[0];
  return (
    newest ??
    devices.find((device) => device.name.startsWith('iPhone')) ??
    devices.find((device) => device.name.startsWith('Pixel')) ??
    devices[0]
  );
}

/**
 * Picks a companion device for the secondary side-by-side column, preferring a second simulator
 * owned/used by the current thread on the opposite platform (iOS ↔ Android), then an unowned
 * booted device of the opposite platform, then any opposite-platform device, then any distinct
 * device.
 */
export function pickSecondaryDevice(
  devices: SimDevice[],
  primaryUdid: string | undefined,
  currentThreadId: string | undefined,
  owners: Record<string, DeviceOwnership> | undefined,
  activeByUdid: Map<string, SimulatorActivityEntry[]>,
): SimDevice | undefined {
  const candidates = devices.filter((entry) => entry.udid !== primaryUdid);
  if (!candidates.length) return undefined;
  const primary = devices.find((entry) => entry.udid === primaryUdid);
  const wantAndroid = primary ? !isAndroidDevice(primary) : true;
  const oppositePlatform = (entry: SimDevice) => isAndroidDevice(entry) === wantAndroid;
  const ownedByThread = (entry: SimDevice) => {
    if (!currentThreadId) return false;
    const key = canonicalUdid(entry.udid);
    return (
      owners?.[key]?.threadOwners.includes(currentThreadId) === true ||
      activeByUdid.get(key)?.some((call) => call.threadId === currentThreadId) === true
    );
  };
  const ownedByOther = (entry: SimDevice) => {
    if (!currentThreadId || !owners) return false;
    const list = owners[canonicalUdid(entry.udid)]?.threadOwners ?? [];
    return list.length > 0 && !list.includes(currentThreadId);
  };

  return (
    candidates.find((entry) => ownedByThread(entry) && oppositePlatform(entry) && booted(entry)) ??
    candidates.find((entry) => ownedByThread(entry) && booted(entry)) ??
    candidates.find((entry) => ownedByThread(entry) && oppositePlatform(entry)) ??
    candidates.find((entry) => oppositePlatform(entry) && booted(entry) && !ownedByOther(entry)) ??
    candidates.find((entry) => oppositePlatform(entry) && !ownedByOther(entry)) ??
    candidates.find((entry) => booted(entry) && !ownedByOther(entry)) ??
    firstDevice(candidates)
  );
}

/** Rounded corners matching the device's display, circular at any size the screen is drawn. */
export function screenCorners(screen: SimScreen): string | undefined {
  const radius = screen.cornerRadiusPt;
  if (!radius) return undefined;
  return `${(radius / screen.widthPt) * 100}% / ${(radius / screen.heightPt) * 100}%`;
}

/** How often the shown pane looks for devices started or stopped elsewhere. */
const RELIST_MS = 5000;

/** Where a pointer at (`clientX`, `clientY`) lands on a screen drawn in `rect`, in its points. */
export function toPoints(
  rect: Pick<DOMRect, 'left' | 'top' | 'width' | 'height'>,
  screen: Pick<SimScreen, 'widthPt' | 'heightPt'>,
  clientX: number,
  clientY: number,
) {
  const clamp = (value: number, max: number) => Math.min(Math.max(value, 0), max);
  return {
    x: clamp(((clientX - rect.left) / rect.width) * screen.widthPt, screen.widthPt),
    y: clamp(((clientY - rect.top) / rect.height) * screen.heightPt, screen.heightPt),
  };
}

const subscribeVisible = (changed: () => void) => {
  document.addEventListener('visibilitychange', changed);
  return () => document.removeEventListener('visibilitychange', changed);
};

/** The folder a saved file is in, by its name, for the pane to say where it went. */
const folderOf = (path: string) => path.split(/[\\/]/).slice(-2, -1)[0] ?? path;

/** One live simulator viewport (canvas, frame channel, pointer/keyboard input, and device bar). */
function SimulatorViewport({
  slot,
  active,
  device,
  devicesLoaded,
  hasAnyDevices,
  booting,
  stopping,
  onSlotAttached,
  reopen,
  maxWidth,
  localDaemon,
  consent,
  ownerIds,
  ownerBusy,
  activeCalls,
  legacyAgentUsing,
  currentThreadId,
  formatThreadTitle,
  hingeOverride,
  setHinge,
  clearHinge,
  onAllowAgent,
  onToggleAgentTools,
  onOpenThread,
  onPressBack,
  onPressHome,
  onPressLock,
  onPressRotate,
  onToggleFoldMenu,
  onFoldClosed,
  onFoldHalf,
  onFoldOpen,
  onSaveScreenshot,
}: {
  slot: Slot;
  active: boolean;
  device: SimDevice | undefined;
  devicesLoaded: boolean;
  hasAnyDevices: boolean;
  booting: boolean;
  stopping: boolean;
  onSlotAttached(slot: Slot, udid: string | undefined): void;
  reopen: number;
  maxWidth: number | null;
  localDaemon: boolean;
  consent: ConsentState | undefined;
  ownerIds: string[];
  ownerBusy: boolean;
  activeCalls: SimulatorActivityEntry[];
  legacyAgentUsing: boolean;
  currentThreadId: string | undefined;
  formatThreadTitle(threadId: string): string;
  hingeOverride: number | undefined;
  setHinge(udid: string, angle: number): void;
  clearHinge(udid: string): void;
  onAllowAgent(udid: string, allowed: boolean): void;
  onToggleAgentTools(enabled: boolean): void;
  onOpenThread(threadId: string): void;
  onPressBack(send: (input: Input) => void): void;
  onPressHome(send: (input: Input) => void): void;
  onPressLock(send: (input: Input) => void): void;
  onPressRotate(rotate: (direction: 'left' | 'right') => void): void;
  onToggleFoldMenu(toggle: () => void): void;
  onFoldClosed(fold: (to: { pose: FoldPose } | { angle: number }) => void): void;
  onFoldHalf(fold: (to: { pose: FoldPose } | { angle: number }) => void): void;
  onFoldOpen(fold: (to: { pose: FoldPose } | { angle: number }) => void): void;
  onSaveScreenshot(run: () => void): void;
}) {
  const [screen, setScreen] = useState<SimScreen & { generation: number }>();
  const [ready, setReady] = useState(false);
  const [viewOnly, setViewOnly] = useState(false);
  const session = useRef(0);
  const attachedUdidRef = useRef<string | undefined>(undefined);
  const [foldMenuOpen, setFoldMenuOpen] = useState(false);
  const foldWrapRef = useRef<HTMLDivElement>(null);
  const [savedNotice, setSavedNotice] = useState<string>();
  const savedTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const earlyScreens = useRef(new Map<number, SimScreen>());
  const awaitingOpenRef = useRef(false);
  const canvas = useRef<HTMLCanvasElement>(null);
  const pressed = useRef(false);
  const inputs = useRef<Promise<unknown>>(Promise.resolve());
  const pendingMove = useRef<{ input: Input } | null>(null);
  const pendingFold = useRef<{ pose: FoldPose | null; angle: number | null } | null>(null);
  const rotations = useRef<Promise<unknown>>(Promise.resolve());

  const effectiveUdid = device?.udid;
  const android = device ? isAndroidDevice(device) : false;
  const rotates = !(device?.foldable && !android);
  const defaultHinge =
    device?.foldable && !android ? (screen && screen.widthPt > screen.heightPt ? 180 : 0) : 180;
  const hinge = hingeOverride ?? device?.foldable?.angle ?? defaultHinge;
  const pose = poseOf(hinge);
  const live = !stopping && !booting && device && booted(device) ? device.udid : undefined;

  // Close open fold menu when switching devices.
  const prevDeviceUdid = useRef(effectiveUdid);
  useEffect(() => {
    if (prevDeviceUdid.current !== effectiveUdid) {
      prevDeviceUdid.current = effectiveUdid;
      setFoldMenuOpen(false);
    }
  }, [effectiveUdid]);

  useEffect(() => () => clearTimeout(savedTimer.current), []);

  useEffect(() => {
    if (!foldMenuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      if (foldWrapRef.current && !foldWrapRef.current.contains(event.target as Node)) {
        setFoldMenuOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setFoldMenuOpen(false);
    };
    document.addEventListener('pointerdown', onPointerDown);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [foldMenuOpen]);

  useEffect(() => {
    if (!active) return;
    let listening = true;
    let stop: (() => void) | undefined;
    listen<{ generation: number; screen: SimScreen }>('simulator-screen', ({ payload }) => {
      if (awaitingOpenRef.current) {
        earlyScreens.current.set(payload.generation, payload.screen);
      }
      setScreen((current) =>
        current?.generation === payload.generation
          ? { ...payload.screen, generation: payload.generation }
          : current,
      );
    }).then(
      (unlisten) => {
        if (listening) stop = unlisten;
        else unlisten();
      },
      (error) => void report(error),
    );
    return () => {
      listening = false;
      stop?.();
    };
  }, [active]);

  useEffect(() => {
    if (!active || !live) {
      if (stopping && attachedUdidRef.current === effectiveUdid) {
        attachedUdidRef.current = undefined;
        onSlotAttached(slot, undefined);
      }
      return;
    }
    attachedUdidRef.current = live;
    onSlotAttached(slot, live);
    let open = true;
    let drawing = false;
    let next: ArrayBuffer | undefined;
    const draw = async () => {
      while (next && open) {
        const frame = next;
        next = undefined;
        drawing = true;
        try {
          const image = await createImageBitmap(new Blob([frame], { type: 'image/jpeg' }));
          const target = canvas.current;
          if (target && open) {
            if (target.width !== image.width) target.width = image.width;
            if (target.height !== image.height) target.height = image.height;
            target.getContext('2d')?.drawImage(image, 0, 0);
            if (image.width > 0 && image.height > 0 && image.width !== image.height) {
              const frameLandscape = image.width > image.height;
              setScreen((current) => {
                if (!current || current.widthPt === current.heightPt) return current;
                if (current.widthPt > current.heightPt === frameLandscape) return current;
                return {
                  ...current,
                  widthPx: current.heightPx,
                  heightPx: current.widthPx,
                  widthPt: current.heightPt,
                  heightPt: current.widthPt,
                };
              });
            }
          }
          image.close();
        } catch (error) {
          void report(error);
        }
        drawing = false;
      }
    };
    const frames = new Channel<ArrayBuffer>();
    frames.onmessage = (frame) => {
      next = frame;
      if (!drawing) void draw();
    };
    session.current += 1;
    const openId = session.current;
    const early = earlyScreens.current;
    awaitingOpenRef.current = true;
    const openArgs: Record<string, unknown> = {
      udid: live,
      maxWidth,
      fps: STREAM_FPS,
      frames,
    };
    if (slot === 'secondary') openArgs.slot = 'secondary';
    invoke<SimScreen & { generation: number }>('simulator_open', openArgs)
      .then((opened) => {
        if (!open || session.current !== openId) return undefined;
        awaitingOpenRef.current = false;
        const told = early.get(opened.generation);
        early.clear();
        setScreen(told ? { ...told, generation: opened.generation } : opened);
        return invoke<boolean>('simulator_connect_input', { generation: opened.generation }).then(
          (connected) => {
            if (!open || session.current !== openId) return;
            if (connected) setReady(true);
            else setViewOnly(true);
          },
        );
      })
      .catch((error) => {
        if (!open || session.current !== openId) return;
        awaitingOpenRef.current = false;
        early.clear();
        void report(error);
      });
    return () => {
      open = false;
      if (session.current === openId) {
        awaitingOpenRef.current = false;
        early.clear();
      }
      session.current += 1;
      pressed.current = false;
      pendingMove.current = null;
      pendingFold.current = null;
      inputs.current = Promise.resolve();
      rotations.current = Promise.resolve();
      setScreen(undefined);
      setReady(false);
      setViewOnly(false);
      setFoldMenuOpen(false);
      void invoke('simulator_close', { slot }).catch(report);
    };
  }, [active, live, stopping, effectiveUdid, maxWidth, reopen, slot, onSlotAttached]);

  const send = (input: Input) => {
    if (!screen || !ready) return;
    const { generation } = screen;
    const sent = session.current;
    if (input.kind === 'touch' && input.phase === 'move') {
      pendingFold.current = null;
      if (pendingMove.current) {
        pendingMove.current.input = input;
        return;
      }
      const moveSlot = { input };
      pendingMove.current = moveSlot;
      inputs.current = inputs.current
        .then(() => {
          if (pendingMove.current === moveSlot) pendingMove.current = null;
          return (
            sent === session.current &&
            invoke('simulator_input', { generation, input: moveSlot.input })
          );
        })
        .catch((error) => sent === session.current && void report(error));
      return;
    }
    pendingMove.current = null;
    pendingFold.current = null;
    inputs.current = inputs.current
      .then(() => sent === session.current && invoke('simulator_input', { generation, input }))
      .catch((error) => sent === session.current && void report(error));
  };

  const queue = (
    chain: React.RefObject<Promise<unknown>>,
    command: (generation: number) => Promise<unknown>,
  ) => {
    if (!screen || !ready) return;
    const { generation } = screen;
    const sent = session.current;
    if (chain === inputs) {
      pendingMove.current = null;
      pendingFold.current = null;
    }
    chain.current = chain.current
      .then(() => sent === session.current && command(generation))
      .catch((error) => sent === session.current && void report(error));
  };

  const rotate = (direction: 'left' | 'right') =>
    queue(rotations, (generation) => invoke('simulator_rotate', { generation, direction }));

  const fold = (to: { pose: FoldPose } | { angle: number }) => {
    if (!screen || !ready || !effectiveUdid) return;
    const target = effectiveUdid;
    const { generation } = screen;
    const sent = session.current;
    const nextAngle = 'pose' in to ? POSE_ANGLES[to.pose] : to.angle;
    setHinge(target, nextAngle);
    const nextPayload = {
      pose: 'pose' in to ? to.pose : null,
      angle: 'angle' in to ? to.angle : null,
    };
    pendingMove.current = null;
    if (pendingFold.current) {
      pendingFold.current.pose = nextPayload.pose;
      pendingFold.current.angle = nextPayload.angle;
      return;
    }
    const foldSlot = { ...nextPayload };
    pendingFold.current = foldSlot;
    inputs.current = inputs.current
      .then(() => {
        if (pendingFold.current === foldSlot) pendingFold.current = null;
        if (sent !== session.current) return;
        return invoke<{ angle: number; screen: SimScreen }>('simulator_fold', {
          generation,
          pose: foldSlot.pose,
          angle: foldSlot.angle,
        }).then((folded) => {
          if (sent !== session.current) return;
          if (!pendingFold.current) {
            setHinge(target, folded.angle);
          }
          setScreen((current) =>
            current?.generation === generation ? { ...folded.screen, generation } : current,
          );
        });
      })
      .catch((error) => {
        if (sent !== session.current) return;
        if (!pendingFold.current) clearHinge(target);
        void report(error);
      });
  };

  const saveScreenshot = () => {
    if (!screen || !device) return;
    invoke<string>('simulator_save_screenshot', {
      generation: screen.generation,
      deviceName: device.name,
    }).then(
      (path) => {
        setSavedNotice(`Saved to ${folderOf(path)}`);
        clearTimeout(savedTimer.current);
        savedTimer.current = setTimeout(() => setSavedNotice(undefined), SAVED_NOTICE_MS);
      },
      (error) => void report(error),
    );
  };

  const shortcut = (event: React.KeyboardEvent<HTMLCanvasElement>) => {
    if (!(event.metaKey || event.ctrlKey) || event.altKey || !screen || !ready) return false;
    const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
    if (key === 'h' && event.shiftKey) send({ kind: 'button', button: 'home' });
    else if (event.shiftKey) return false;
    else if (key === 'l') send({ kind: 'button', button: 'lock' });
    else if (key === 'ArrowUp') send({ kind: 'button', button: 'volumeUp' });
    else if (key === 'ArrowDown') send({ kind: 'button', button: 'volumeDown' });
    else if ((key === 'ArrowRight' || key === 'ArrowLeft') && rotates) {
      if (!event.repeat) rotate(key === 'ArrowRight' ? 'right' : 'left');
    } else return false;
    return true;
  };

  const touch = (phase: 'down' | 'move' | 'up', event: React.PointerEvent<HTMLCanvasElement>) => {
    if (!screen) return;
    send({
      kind: 'touch',
      phase,
      ...toPoints(
        event.currentTarget.getBoundingClientRect(),
        screen,
        event.clientX,
        event.clientY,
      ),
    });
  };

  const activeCall = localDaemon && live ? activeCalls[0] : undefined;
  const showAgentBanner =
    localDaemon && live !== undefined && (Boolean(activeCall) || legacyAgentUsing);

  return (
    <>
      {device && consent && consent.agentToolsEnabled && !consent.deviceAllowed && (
        <div className="simulator-consent-bar">
          <span>Agent access to {device.name} is off.</span>
          <button type="button" onClick={() => onAllowAgent(device.udid, true)}>
            Let agent use it
          </button>
        </div>
      )}
      {device && consent && !consent.agentToolsEnabled && (
        <div className="simulator-consent-bar">
          <span>Agent simulator tools are disabled.</span>
          <button type="button" onClick={() => onToggleAgentTools(true)}>
            Enable
          </button>
        </div>
      )}
      {device && stopping ? (
        <div className="simulator-empty simulator-loading" role="status">
          <span className="simulator-spinner" aria-hidden="true" />
          <span>Stopping {device.name}…</span>
        </div>
      ) : device && booting ? (
        <div className="simulator-empty simulator-loading" role="status">
          <span className="simulator-spinner" aria-hidden="true" />
          <span>Starting {device.name}…</span>
        </div>
      ) : device && booted(device) ? (
        <div className="simulator-stage">
          {showAgentBanner && (
            <p className="simulator-agent" role="status">
              {activeCall ? (
                activeCall.threadId === currentThreadId ? (
                  `This thread is using this device (${activeCall.action})`
                ) : (
                  <>
                    <button
                      type="button"
                      className="simulator-thread-link"
                      onClick={() => onOpenThread(activeCall.threadId)}
                    >
                      {formatThreadTitle(activeCall.threadId)}
                    </button>
                    <span>is using this device ({activeCall.action})</span>
                  </>
                )
              ) : (
                'Agent is using this device'
              )}
            </p>
          )}
          {localDaemon && ownerIds.length > 0 && !ownerIds.includes(currentThreadId ?? '') && (
            <div className="simulator-owner-bar" role="status">
              <span>{ownerBusy ? 'In use by' : 'Owned by'}</span>
              {ownerIds.map((ownerId, index) => (
                <span key={ownerId}>
                  {index > 0 ? ', ' : ''}
                  <button
                    type="button"
                    className="simulator-thread-link"
                    onClick={() => onOpenThread(ownerId)}
                  >
                    {formatThreadTitle(ownerId)}
                  </button>
                </span>
              ))}
              {!ownerBusy && <span>(idle)</span>}
            </div>
          )}
          {!screen && (
            <div
              className="simulator-screen-loading"
              role="status"
              aria-label={`Connecting to ${device.name}`}
            >
              <span className="simulator-spinner" aria-hidden="true" />
            </div>
          )}
          <div
            className="simulator-screen-frame"
            data-ready={screen ? '' : undefined}
            style={
              screen
                ? {
                    aspectRatio: `${screen.widthPt} / ${screen.heightPt}`,
                    borderRadius: screenCorners(screen),
                  }
                : undefined
            }
          >
            <canvas
              ref={canvas}
              className="simulator-screen"
              data-slot={slot}
              data-ready={screen ? '' : undefined}
              data-input-ready={ready ? '' : undefined}
              data-view-only={viewOnly ? '' : undefined}
              style={
                screen
                  ? {
                      aspectRatio: `${screen.widthPt} / ${screen.heightPt}`,
                      borderRadius: screenCorners(screen),
                    }
                  : undefined
              }
              tabIndex={0}
              aria-label={`${device.name} screen`}
              onPointerDown={(event) => {
                event.currentTarget.setPointerCapture(event.pointerId);
                event.currentTarget.focus();
                pressed.current = true;
                touch('down', event);
              }}
              onPointerMove={(event) => {
                if (pressed.current) touch('move', event);
              }}
              onPointerUp={(event) => {
                if (!pressed.current) return;
                pressed.current = false;
                touch('up', event);
              }}
              onPointerCancel={(event) => {
                if (!pressed.current) return;
                pressed.current = false;
                touch('up', event);
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (shortcut(event)) {
                  event.preventDefault();
                  event.stopPropagation();
                  return;
                }
                if (event.metaKey || event.ctrlKey) return;
                const key = KEYS[event.key];
                if (key) send({ kind: 'key', key });
                else if (event.key.length === 1) send({ kind: 'text', text: event.key });
                else return;
                event.preventDefault();
              }}
            />
            {device.foldable && ready && pose === 'half_open' && (
              <div
                className="simulator-fold-crease"
                aria-hidden="true"
                style={
                  {
                    '--fold-bend': Math.min(1, Math.max(0.15, (180 - hinge) / 144)).toFixed(3),
                  } as React.CSSProperties
                }
              />
            )}
          </div>
          {savedNotice && (
            <p className="simulator-note" role="status">
              {savedNotice}
            </p>
          )}
          {viewOnly && (
            <p className="simulator-note">
              Touches and keys need Xcode 27 or later. This Xcode&apos;s simulators only show their
              screen here.
            </p>
          )}
        </div>
      ) : (
        <p className="simulator-empty">
          {!devicesLoaded
            ? ''
            : !hasAnyDevices
              ? 'No simulators found. Add an iOS simulator in Xcode or an Android virtual device in Android Studio.'
              : 'Start the simulator to see it here.'}
        </p>
      )}
      {device && booted(device) && !stopping && !booting && (
        <div className="simulator-device-controls" role="toolbar" aria-label="Device controls">
          {android && (
            <button
              type="button"
              aria-label="Back"
              data-tooltip="Back"
              disabled={!ready}
              onClick={() => onPressBack(send)}
            >
              <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
                <path
                  d="M10.5 3.5L5.5 8l5 4.5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          )}
          <button
            type="button"
            aria-label="Home"
            data-tooltip="Home (⌘⇧H)"
            disabled={!ready}
            onClick={() => onPressHome(send)}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
              <rect
                x="3.5"
                y="1.5"
                width="9"
                height="13"
                rx="2"
                fill="none"
                stroke="currentColor"
              />
              <path d="M6.5 12h3" stroke="currentColor" strokeLinecap="round" />
            </svg>
          </button>
          <button
            type="button"
            aria-label="Lock"
            data-tooltip="Lock (⌘L)"
            disabled={!ready}
            onClick={() => onPressLock(send)}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
              <rect x="3.5" y="7" width="9" height="7" rx="1.5" fill="none" stroke="currentColor" />
              <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" fill="none" stroke="currentColor" />
            </svg>
          </button>
          {rotates && (
            <button
              type="button"
              aria-label="Rotate"
              data-tooltip="Rotate clockwise (⌘→)"
              disabled={!ready}
              onClick={() => onPressRotate(rotate)}
            >
              <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
                <path
                  d="M12.5 8a4.5 4.5 0 1 1-1.3-3.2L13 6.5M13 3v3.5H9.5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          )}
          {device.foldable && (
            <div className="simulator-fold-wrap" ref={foldWrapRef}>
              <button
                type="button"
                aria-label="Fold"
                aria-expanded={foldMenuOpen}
                aria-pressed={foldMenuOpen}
                data-tooltip={
                  foldMenuOpen ? undefined : `Fold · ${POSE_LABELS[pose]} (${Math.round(hinge)}°)`
                }
                disabled={!ready}
                onClick={() => onToggleFoldMenu(() => setFoldMenuOpen((open) => !open))}
              >
                <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
                  {pose === 'closed' ? (
                    <>
                      <rect
                        x="4.5"
                        y="2"
                        width="7"
                        height="12"
                        rx="1.5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.3"
                      />
                      <path
                        d="M11.5 4.5h1.25a.75.75 0 0 1 .75.75v5.5a.75.75 0 0 1-.75.75H11.5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.2"
                      />
                    </>
                  ) : pose === 'half_open' ? (
                    <path
                      d="M2 4l6-1.5L14 4v8.5L8 11l-6 1.5zM8 2.5V11"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.3"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  ) : (
                    <>
                      <rect
                        x="1.5"
                        y="3.5"
                        width="13"
                        height="9"
                        rx="1.5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.3"
                      />
                      <path
                        d="M8 3.5v9"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.2"
                        strokeDasharray="2 1.5"
                      />
                    </>
                  )}
                </svg>
              </button>
              {foldMenuOpen && (
                <div className="simulator-fold-popover" role="dialog" aria-label="Fold posture">
                  <div className="simulator-pose-group" role="group" aria-label="Fold presets">
                    <button
                      type="button"
                      aria-label="Closed"
                      aria-pressed={pose === 'closed'}
                      disabled={!ready}
                      onClick={() => onFoldClosed(fold)}
                    >
                      Closed
                    </button>
                    <button
                      type="button"
                      aria-label="Half open"
                      aria-pressed={pose === 'half_open'}
                      disabled={!ready}
                      onClick={() => onFoldHalf(fold)}
                    >
                      Half
                    </button>
                    <button
                      type="button"
                      aria-label="Open"
                      aria-pressed={pose === 'open'}
                      disabled={!ready}
                      onClick={() => onFoldOpen(fold)}
                    >
                      Open
                    </button>
                  </div>
                  <label className="simulator-hinge-row">
                    <span className="simulator-hinge-label">Hinge</span>
                    <input
                      type="range"
                      aria-label="Hinge angle"
                      min={0}
                      max={180}
                      step={1}
                      value={Math.min(180, Math.max(0, Math.round(hinge)))}
                      disabled={!ready}
                      onChange={(event) => fold({ angle: Number(event.target.value) })}
                    />
                    <span className="simulator-hinge-value">{Math.round(hinge)}°</span>
                  </label>
                </div>
              )}
            </div>
          )}
          <button
            type="button"
            aria-label="Save screenshot"
            data-tooltip="Save screenshot to Desktop"
            disabled={!screen}
            onClick={() => onSaveScreenshot(saveScreenshot)}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
              <rect x="2" y="4" width="12" height="9" rx="1.5" fill="none" stroke="currentColor" />
              <circle cx="8" cy="8.5" r="2.2" fill="none" stroke="currentColor" />
              <path d="M5.5 4l1-1.5h3l1 1.5" fill="none" stroke="currentColor" />
            </svg>
          </button>
        </div>
      )}
    </>
  );
}

/**
 * Live local simulators (iOS Simulator and Android Emulator): isolated per-thread ownership by
 * default (with an Isolated ↔ Shared toggle), single or side-by-side dual streaming (e.g. iOS +
 * Android), and an All-running roster showing every live simulator and the thread owning/using it.
 */
export function SimulatorPane({
  active: shown,
  agentDevices,
  agentActivity,
  thread,
  threads,
  warps,
  select,
}: {
  active: boolean;
  /** The devices this window's daemon's agents act on now (`agentSimulatorDevices`). */
  agentDevices?: string;
  /** Encoded `<udid>\t<threadId>\t<action>` lines of running simulator calls on this daemon. */
  agentActivity?: string;
  thread?: Thread;
  threads?: Thread[];
  warps?: Warp[];
  select?(id: string): void;
}) {
  const windowVisible = useSyncExternalStore(
    subscribeVisible,
    () => document.visibilityState === 'visible',
  );
  const active = shown && windowVisible;
  const [devices, setDevices] = useState<SimDevice[]>();
  const [udid, setUdid] = useState<string>();
  const [secondaryUdid, setSecondaryUdid] = useState<string>();
  const [sideBySide, setSideBySide] = useState(false);
  const [showAllRunning, setShowAllRunning] = useState(false);
  const [bootingUdids, setBootingUdids] = useState<string[]>([]);
  const [localDaemon, setLocalDaemon] = useState(false);
  const localDaemonRef = useRef(false);
  const [consentByUdid, setConsentByUdid] = useState<Record<string, ConsentState>>({});
  const consentSeqByUdid = useRef(new Map<string, number>());
  const daemonEpoch = useRef(0);
  const [ownersMap, setOwnersMap] = useState<Record<string, DeviceOwnership>>();
  const [stoppingUdids, setStoppingUdids] = useState<string[]>([]);
  const stoppingUdidsRef = useRef<string[]>([]);
  const [reopenBySlot, setReopenBySlot] = useState<Record<Slot, number>>({
    primary: 0,
    secondary: 0,
  });
  const [displayMenuOpen, setDisplayMenuOpen] = useState(false);
  const [hinges, setHinges] = useState<Record<string, number>>({});
  const lastHostHingesRef = useRef<Record<string, number | undefined>>({});
  const shownRef = useRef(shown);
  const sideBySideStateRef = useRef(sideBySide);
  const attachedBySlotRef = useRef<Partial<Record<Slot, string>>>({});

  const onSlotAttached = useCallback((slot: Slot, nextUdid: string | undefined) => {
    attachedBySlotRef.current[slot] = nextUdid;
  }, []);

  const [picked, setPicked] = useState(false);
  const pickedRef = useRef(false);
  const [secondaryPicked, setSecondaryPicked] = useState(false);
  const threadId = thread?.id;

  useEffect(() => {
    shownRef.current = shown;
    if (!shown) return;
    const attachedBySlot = attachedBySlotRef.current;
    const stoppingList = stoppingUdidsRef;
    return () => {
      setDisplayMenuOpen(false);
      const split = sideBySideStateRef.current;
      for (const slot of ['primary', 'secondary'] as const) {
        const target = attachedBySlot[slot];
        if (target && !stoppingList.current.includes(target)) {
          attachedBySlot[slot] = undefined;
          const args: Record<string, unknown> = { udid: target };
          if (slot === 'secondary' || split) args.slot = slot;
          void invoke('simulator_detach', args).catch(report);
        }
      }
    };
  }, [shown]);

  // Reset auto-selection pin when switching to a different thread.
  const prevThreadId = useRef(threadId);
  useEffect(() => {
    if (prevThreadId.current === threadId) return;
    prevThreadId.current = threadId;
    pickedRef.current = false;
    setPicked(false);
    setSecondaryPicked(false);
  }, [threadId]);

  const clearHinge = useCallback((target: string) => {
    setHinges((current) => {
      if (!(target in current)) return current;
      const next = { ...current };
      delete next[target];
      return next;
    });
  }, []);

  const setDeviceHinge = useCallback((target: string, angle: number) => {
    setHinges((current) => ({ ...current, [target]: angle }));
  }, []);

  const threadById = useMemo(
    () => new Map((threads ?? []).map((entry) => [entry.id, entry])),
    [threads],
  );
  const warpById = useMemo(() => new Map((warps ?? []).map((entry) => [entry.id, entry])), [warps]);

  const formatThreadTitle = useCallback(
    (id: string, withWarp = false) => {
      const found = threadById.get(id);
      const title = found?.title?.trim() || (found ? 'Untitled' : id.slice(0, 8));
      if (!withWarp || !found?.warp) return title;
      const warp = warpById.get(found.warp);
      return warp ? `${warp.name} · ${title}` : title;
    },
    [threadById, warpById],
  );

  const parsedActivity = useMemo(
    () => (localDaemon ? parseSimulatorActivity(agentActivity) : []),
    [localDaemon, agentActivity],
  );
  const activityByUdid = useMemo(() => {
    const map = new Map<string, SimulatorActivityEntry[]>();
    for (const entry of parsedActivity) {
      const list = map.get(entry.udid);
      if (list) list.push(entry);
      else map.set(entry.udid, [entry]);
    }
    return map;
  }, [parsedActivity]);

  const localAgentDevices = useMemo(() => {
    if (!localDaemon) return [];
    const set = new Set<string>();
    if (agentDevices) {
      for (const line of agentDevices.split('\n')) {
        if (line) set.add(line);
      }
    }
    for (const entry of parsedActivity) {
      set.add(entry.udid);
    }
    return [...set];
  }, [localDaemon, agentDevices, parsedActivity]);

  const parentOrAuthorOf = useCallback(
    (id: string): string | undefined => {
      const found = threadById.get(id);
      if (!found) return undefined;
      if (found.parent) return found.parent;
      if (found.role?.kind === 'reviewer') return found.role.author;
      return undefined;
    },
    [threadById],
  );

  const isDescendantOf = useCallback(
    (candidateThreadId: string, ancestorId: string): boolean => {
      if (candidateThreadId === ancestorId) return true;
      const visited = new Set<string>([candidateThreadId]);
      let current = parentOrAuthorOf(candidateThreadId);
      while (current) {
        if (current === ancestorId) return true;
        if (visited.has(current)) break;
        visited.add(current);
        current = parentOrAuthorOf(current);
      }
      return false;
    },
    [parentOrAuthorOf],
  );

  const belongsToCurrentThreadFamily = useCallback(
    (candidateThreadId: string): boolean => {
      if (!threadId) return false;
      return isDescendantOf(candidateThreadId, threadId);
    },
    [threadId, isDescendantOf],
  );

  const isOwnerFamilyBusy = useCallback(
    (ownerIds: string[]): boolean => {
      if (ownerIds.length === 0) return false;
      for (const entry of threads ?? []) {
        if (entry.placement === 'retired') continue;
        const busy = Boolean(
          entry.status === 'running' ||
          entry.status === 'waiting' ||
          entry.status === 'delegating' ||
          entry.activeTurn,
        );
        if (!busy) continue;
        if (ownerIds.some((ownerId) => isDescendantOf(entry.id, ownerId))) {
          return true;
        }
      }
      return false;
    },
    [threads, isDescendantOf],
  );

  const isOwnedOrUsedByCurrentThread = useCallback(
    (entry: SimDevice): boolean => {
      if (!localDaemon || !threadId) return false;
      const key = canonicalUdid(entry.udid);
      const ownerList = ownersMap?.[key]?.threadOwners ?? [];
      if (ownerList.includes(threadId)) return true;
      const calls = activityByUdid.get(key) ?? [];
      return calls.some((call) => belongsToCurrentThreadFamily(call.threadId));
    },
    [localDaemon, threadId, ownersMap, activityByUdid, belongsToCurrentThreadFamily],
  );

  const isOwnedByOtherThread = useCallback(
    (entry: SimDevice): boolean => {
      if (!localDaemon || !threadId || !ownersMap) return false;
      const ownerList = ownersMap[canonicalUdid(entry.udid)]?.threadOwners ?? [];
      return ownerList.length > 0 && !ownerList.includes(threadId);
    },
    [localDaemon, threadId, ownersMap],
  );

  const matchedDevice = useMemo(() => {
    if (picked || !devices?.length) return undefined;
    if (localDaemon && threadId) {
      const activeMine = devices.find((entry) => {
        const calls = activityByUdid.get(canonicalUdid(entry.udid)) ?? [];
        return calls.some((call) => belongsToCurrentThreadFamily(call.threadId));
      });
      if (activeMine) return activeMine;
      const ownedBooted = devices.find(
        (entry) => booted(entry) && isOwnedOrUsedByCurrentThread(entry),
      );
      if (ownedBooted) return ownedBooted;
      const ownedAny = devices.find((entry) => isOwnedOrUsedByCurrentThread(entry));
      if (ownedAny) return ownedAny;
      if (localAgentDevices.length > 0) {
        const freeActive = devices.find(
          (entry) =>
            localAgentDevices.includes(canonicalUdid(entry.udid)) && !isOwnedByOtherThread(entry),
        );
        if (freeActive) return freeActive;
      }
      const unownedPool = devices.filter((entry) => !isOwnedByOtherThread(entry));
      if (unownedPool.length > 0) return firstDevice(unownedPool);
    }
    if (localAgentDevices.length > 0) {
      return (
        devices.find(
          (entry) => udid === entry.udid && localAgentDevices.includes(canonicalUdid(entry.udid)),
        ) ?? devices.find((entry) => localAgentDevices.includes(canonicalUdid(entry.udid)))
      );
    }
    return undefined;
  }, [
    picked,
    devices,
    localDaemon,
    threadId,
    activityByUdid,
    belongsToCurrentThreadFamily,
    isOwnedOrUsedByCurrentThread,
    localAgentDevices,
    isOwnedByOtherThread,
    udid,
  ]);

  const effectiveUdid = matchedDevice?.udid ?? udid;
  const orderedDevices = useMemo(() => (devices ? orderDevices(devices) : undefined), [devices]);
  const device = devices?.find((entry) => entry.udid === effectiveUdid);

  const effectiveSecondaryUdid = useMemo(() => {
    if (!sideBySide || !devices?.length) return undefined;
    if (
      secondaryPicked &&
      secondaryUdid &&
      secondaryUdid !== effectiveUdid &&
      devices.some((entry) => entry.udid === secondaryUdid)
    ) {
      return secondaryUdid;
    }
    return pickSecondaryDevice(devices, effectiveUdid, threadId, ownersMap, activityByUdid)?.udid;
  }, [
    sideBySide,
    devices,
    secondaryPicked,
    secondaryUdid,
    effectiveUdid,
    threadId,
    ownersMap,
    activityByUdid,
  ]);
  const secondaryDevice = devices?.find((entry) => entry.udid === effectiveSecondaryUdid);

  const effectiveUdidRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    effectiveUdidRef.current = effectiveUdid;
  }, [effectiveUdid]);

  useEffect(() => {
    sideBySideStateRef.current = sideBySide;
    if (!sideBySide && shownRef.current) {
      const sec = attachedBySlotRef.current.secondary;
      attachedBySlotRef.current.secondary = undefined;
      if (
        sec &&
        !stoppingUdidsRef.current.includes(sec) &&
        sec !== effectiveUdidRef.current &&
        sec !== attachedBySlotRef.current.primary
      ) {
        void invoke('simulator_detach', { udid: sec, slot: 'secondary' }).catch(report);
      }
    }
  }, [sideBySide]);

  const effectiveSecondaryRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    effectiveSecondaryRef.current = effectiveSecondaryUdid;
  }, [effectiveSecondaryUdid]);

  const nextConsentSeq = (target: string) => {
    const next = (consentSeqByUdid.current.get(target) ?? 0) + 1;
    consentSeqByUdid.current.set(target, next);
    return { seq: next, epoch: daemonEpoch.current };
  };

  const refreshConsent = useCallback((target: string | undefined) => {
    if (!target) return;
    const { seq, epoch } = nextConsentSeq(target);
    void invoke<ConsentState | null>('simulator_consent_state', { udid: target }).then(
      (state) => {
        if (epoch !== daemonEpoch.current || consentSeqByUdid.current.get(target) !== seq) {
          return;
        }
        if (state && typeof state.agentToolsEnabled === 'boolean') {
          setConsentByUdid((current) => ({ ...current, [target]: state }));
        } else {
          setConsentByUdid((current) => {
            if (!(target in current)) return current;
            const copy = { ...current };
            delete copy[target];
            return copy;
          });
        }
      },
      () => {
        if (epoch === daemonEpoch.current && consentSeqByUdid.current.get(target) === seq) {
          setConsentByUdid((current) => {
            if (!(target in current)) return current;
            const copy = { ...current };
            delete copy[target];
            return copy;
          });
        }
      },
    );
  }, []);

  const refreshOwners = useCallback(() => {
    if (!localDaemonRef.current) return;
    const epoch = daemonEpoch.current;
    void invoke<Record<string, DeviceOwnership> | null>('simulator_owners').then(
      (owners) => {
        if (epoch !== daemonEpoch.current) return;
        setOwnersMap(owners ?? undefined);
      },
      () => {
        if (epoch === daemonEpoch.current) setOwnersMap(undefined);
      },
    );
  }, []);

  const list = useCallback(
    () =>
      invoke<SimDevice[]>('simulator_devices').then(
        (listed) => {
          setDevices(listed);
          const prevHost = lastHostHingesRef.current;
          const nextHost: Record<string, number | undefined> = {};
          for (const entry of listed) {
            nextHost[entry.udid] = entry.foldable?.angle ?? undefined;
          }
          lastHostHingesRef.current = nextHost;
          setHinges((current) => {
            let changed = false;
            let next = current;
            for (const entry of listed) {
              const hostAngle = nextHost[entry.udid];
              if (entry.udid in next) {
                const externallyChanged =
                  hostAngle !== undefined &&
                  prevHost[entry.udid] !== hostAngle &&
                  hostAngle !== next[entry.udid];
                if (!booted(entry) || externallyChanged) {
                  if (!changed) {
                    next = { ...next };
                    changed = true;
                  }
                  delete next[entry.udid];
                }
              }
            }
            return changed ? next : current;
          });
          setUdid((current) =>
            current &&
            listed.some((entry) => entry.udid === current) &&
            (pickedRef.current || current === firstDevice(listed)?.udid)
              ? current
              : firstDevice(listed)?.udid,
          );
          const displayed = effectiveUdidRef.current;
          refreshConsent(
            displayed && listed.some((entry) => entry.udid === displayed)
              ? displayed
              : firstDevice(listed)?.udid,
          );
          const secondary = effectiveSecondaryRef.current;
          if (secondary && listed.some((entry) => entry.udid === secondary)) {
            refreshConsent(secondary);
          }
          refreshOwners();
        },
        (error) => {
          setDevices([]);
          void report(error);
        },
      ),
    [refreshConsent, refreshOwners],
  );

  // Refresh the device list and ownership when local-daemon agent simulator activity changes.
  const prevActivitySig = useRef('');
  useEffect(() => {
    const current = localDaemon ? `${agentDevices ?? ''}|${agentActivity ?? ''}` : '';
    const prev = prevActivitySig.current;
    prevActivitySig.current = current;
    if (!active || (!current && !prev) || current === prev) return;
    void list();
  }, [active, localDaemon, agentDevices, agentActivity, list]);

  useEffect(() => {
    if (!active) return;
    let current = true;
    const clearRemote = () => {
      localDaemonRef.current = false;
      setLocalDaemon(false);
      daemonEpoch.current += 1;
      consentSeqByUdid.current.clear();
      setConsentByUdid({});
      setOwnersMap(undefined);
    };
    const checkLocal = () =>
      invoke<boolean>('simulator_is_local_daemon').then(
        (local) => {
          if (!current) return;
          const isLocal = local === true;
          if (isLocal) {
            const becameLocal = !localDaemonRef.current;
            localDaemonRef.current = true;
            setLocalDaemon(true);
            if (becameLocal) refreshOwners();
          } else {
            clearRemote();
          }
        },
        () => {
          if (!current) return;
          clearRemote();
        },
      );
    void checkLocal();
    void list();
    const timer = setInterval(() => {
      void checkLocal();
      void list();
    }, RELIST_MS);
    return () => {
      current = false;
      clearInterval(timer);
    };
  }, [active, list, refreshOwners]);

  useEffect(() => {
    if (!active || !effectiveUdid) return;
    refreshConsent(effectiveUdid);
  }, [active, effectiveUdid, refreshConsent]);

  useEffect(() => {
    if (!active || !sideBySide || !effectiveSecondaryUdid) return;
    refreshConsent(effectiveSecondaryUdid);
  }, [active, sideBySide, effectiveSecondaryUdid, refreshConsent]);

  const primaryConsent = effectiveUdid ? consentByUdid[effectiveUdid] : undefined;
  const secondaryConsent = effectiveSecondaryUdid
    ? consentByUdid[effectiveSecondaryUdid]
    : undefined;
  const anyConsent = primaryConsent ?? secondaryConsent ?? Object.values(consentByUdid)[0];
  const isolationSupported = anyConsent?.isolationMode !== undefined;

  const bootDevice = async (targetUdid: string | undefined, slot: Slot) => {
    if (!targetUdid || bootingUdids.includes(targetUdid)) return;
    if (slot === 'primary') {
      pickedRef.current = true;
      setPicked(true);
      setUdid(targetUdid);
    } else {
      setSecondaryPicked(true);
      setSecondaryUdid(targetUdid);
    }
    clearHinge(targetUdid);
    setBootingUdids((current) =>
      current.includes(targetUdid) ? current : [...current, targetUdid],
    );
    try {
      const targetConsent = consentByUdid[targetUdid];
      const shouldBindThread =
        localDaemon &&
        isolationSupported &&
        Boolean(threadId) &&
        (targetConsent
          ? targetConsent.deviceIsolated !== false
          : anyConsent?.isolationMode === 'isolated');
      await invoke(
        'simulator_boot',
        shouldBindThread ? { udid: targetUdid, threadId } : { udid: targetUdid },
      );
      if (!shownRef.current) {
        const detachArgs: Record<string, unknown> = { udid: targetUdid };
        if (slot === 'secondary') detachArgs.slot = 'secondary';
        void invoke('simulator_detach', detachArgs).catch(report);
        return;
      }
      await list();
      window.dispatchEvent(new Event(SIMULATORS_CHANGED_EVENT));
    } catch (error) {
      void report(error);
    } finally {
      setBootingUdids((current) => current.filter((entry) => entry !== targetUdid));
    }
  };

  const allowAgentOnDevice = async (targetUdid: string, allowed: boolean) => {
    const { seq, epoch } = nextConsentSeq(targetUdid);
    try {
      const updated = await invoke<ConsentState>('simulator_set_consent', {
        udid: targetUdid,
        allowed,
      });
      if (epoch !== daemonEpoch.current || consentSeqByUdid.current.get(targetUdid) !== seq) {
        return;
      }
      setConsentByUdid((current) => ({ ...current, [targetUdid]: updated }));
    } catch (error) {
      void report(error);
    }
  };

  const toggleAgentTools = async (enabled: boolean) => {
    const target = effectiveUdid;
    daemonEpoch.current += 1;
    const epoch = daemonEpoch.current;
    try {
      await invoke<ConsentState>('simulator_set_agent_enabled', { enabled });
      if (epoch !== daemonEpoch.current) return;
      if (target) {
        const refreshed = await invoke<ConsentState | null>('simulator_consent_state', {
          udid: target,
        });
        if (epoch !== daemonEpoch.current) return;
        if (refreshed && typeof refreshed.agentToolsEnabled === 'boolean') {
          setConsentByUdid((current) => {
            const next: Record<string, ConsentState> = {};
            for (const [key, prev] of Object.entries(current)) {
              next[key] =
                key === target
                  ? refreshed
                  : { ...prev, agentToolsEnabled: refreshed.agentToolsEnabled };
            }
            next[target] = refreshed;
            return next;
          });
        } else {
          setConsentByUdid({});
        }
      }
      if (effectiveSecondaryUdid) refreshConsent(effectiveSecondaryUdid);
    } catch (error) {
      void report(error);
    }
  };

  const toggleIsolationMode = async (isolated: boolean) => {
    const target = effectiveUdid;
    daemonEpoch.current += 1;
    const epoch = daemonEpoch.current;
    try {
      const updated = await invoke<ConsentState>('simulator_set_isolation', {
        isolated,
        udid: target ?? null,
      });
      if (epoch !== daemonEpoch.current) return;
      if (updated) {
        const mode = updated.isolationMode ?? (isolated ? 'isolated' : 'shared');
        setConsentByUdid((current) => {
          const next: Record<string, ConsentState> = {};
          for (const [key, prev] of Object.entries(current)) {
            next[key] =
              key === target
                ? updated
                : {
                    ...prev,
                    isolationMode: mode,
                    deviceIsolated: mode === 'isolated' && !prev.deviceSharedOverride,
                  };
          }
          if (target) next[target] = updated;
          return next;
        });
      }
      if (effectiveSecondaryUdid) refreshConsent(effectiveSecondaryUdid);
    } catch (error) {
      void report(error);
    }
  };

  const toggleDeviceShared = async (targetUdid: string, shared: boolean) => {
    const { seq, epoch } = nextConsentSeq(targetUdid);
    try {
      const updated = await invoke<ConsentState>('simulator_set_device_shared', {
        udid: targetUdid,
        shared,
      });
      if (epoch !== daemonEpoch.current || consentSeqByUdid.current.get(targetUdid) !== seq) {
        return;
      }
      setConsentByUdid((current) => ({ ...current, [targetUdid]: updated }));
    } catch (error) {
      void report(error);
    }
  };

  const releaseDeviceOwner = useCallback(
    async (targetUdid: string, ownerThreadId?: string) => {
      try {
        await invoke('simulator_release_thread', {
          udid: targetUdid,
          threadId: ownerThreadId ?? null,
        });
        refreshOwners();
        await list();
        window.dispatchEvent(new Event(SIMULATORS_CHANGED_EVENT));
      } catch (error) {
        void report(error);
      }
    },
    [list, refreshOwners],
  );

  const claimDeviceForThread = useCallback(
    async (targetUdid: string) => {
      if (!threadId) return;
      try {
        await invoke('simulator_claim_thread', {
          udid: targetUdid,
          threadId,
        });
        refreshOwners();
        await list();
        window.dispatchEvent(new Event(SIMULATORS_CHANGED_EVENT));
      } catch (error) {
        void report(error);
      }
    },
    [list, refreshOwners, threadId],
  );

  const openOwnerThread = (targetThreadId: string) => {
    select?.(targetThreadId);
  };

  const shutdownDevice = async (targetUdid: string | undefined, slot?: Slot) => {
    if (!targetUdid || stoppingUdids.includes(targetUdid)) return;
    if (slot === 'primary') {
      pickedRef.current = true;
      setPicked(true);
      setUdid(targetUdid);
    } else if (slot === 'secondary') {
      setSecondaryPicked(true);
      setSecondaryUdid(targetUdid);
    }
    clearHinge(targetUdid);
    setDisplayMenuOpen(false);
    if (!stoppingUdidsRef.current.includes(targetUdid)) {
      stoppingUdidsRef.current = [...stoppingUdidsRef.current, targetUdid];
    }
    setStoppingUdids((current) =>
      current.includes(targetUdid) ? current : [...current, targetUdid],
    );
    try {
      await invoke('simulator_shutdown', { udid: targetUdid });
      await list();
      window.dispatchEvent(new Event(SIMULATORS_CHANGED_EVENT));
    } catch (error) {
      void report(error);
      if (effectiveUdidRef.current === targetUdid) {
        setReopenBySlot((current) => ({ ...current, primary: current.primary + 1 }));
      }
      if (effectiveSecondaryRef.current === targetUdid) {
        setReopenBySlot((current) => ({ ...current, secondary: current.secondary + 1 }));
      }
      await list();
    } finally {
      stoppingUdidsRef.current = stoppingUdidsRef.current.filter((entry) => entry !== targetUdid);
      setStoppingUdids((current) => current.filter((entry) => entry !== targetUdid));
    }
  };

  const toggleDisplayMenu = () => {
    setDisplayMenuOpen((open) => !open);
  };

  const toggleSideBySide = () => {
    setShowAllRunning(false);
    setSideBySide((current) => {
      const next = !current;
      if (next && devices?.length) {
        const pickedPair = pickSecondaryDevice(
          devices,
          effectiveUdid,
          threadId,
          ownersMap,
          activityByUdid,
        );
        if (pickedPair) {
          setSecondaryUdid(pickedPair.udid);
          setSecondaryPicked(false);
        }
      }
      return next;
    });
  };

  const toggleAllRunning = () => {
    setDisplayMenuOpen(false);
    setShowAllRunning((open) => !open);
  };

  const switchThreadDevice = (nextUdid: string) => {
    pickedRef.current = true;
    setPicked(true);
    setUdid(nextUdid);
  };

  const watchRunningDevice = (primaryTarget: string, secondaryTarget?: string) => {
    setShowAllRunning(false);
    pickedRef.current = true;
    setPicked(true);
    setUdid(primaryTarget);
    if (secondaryTarget) {
      setSecondaryPicked(true);
      setSecondaryUdid(secondaryTarget);
      setSideBySide(true);
    } else {
      setSideBySide(false);
    }
  };

  const selectSlotDevice = (slot: Slot, value: string) => {
    if (!value) return;
    setDisplayMenuOpen(false);
    if (slot === 'primary') {
      pickedRef.current = true;
      setPicked(true);
      setUdid(value);
    } else {
      setSecondaryPicked(true);
      setSecondaryUdid(value);
    }
  };

  const pressBack = (send: (input: Input) => void) => {
    send({ kind: 'button', button: 'back' });
  };
  const pressHome = (send: (input: Input) => void) => {
    send({ kind: 'button', button: 'home' });
  };
  const pressLock = (send: (input: Input) => void) => {
    send({ kind: 'button', button: 'lock' });
  };
  const pressRotate = (rotate: (direction: 'left' | 'right') => void) => {
    rotate('right');
  };
  const pressFoldMenu = (toggle: () => void) => {
    toggle();
  };
  const pressFoldClosed = (fold: (to: { pose: FoldPose } | { angle: number }) => void) => {
    fold({ pose: 'closed' });
  };
  const pressFoldHalf = (fold: (to: { pose: FoldPose } | { angle: number }) => void) => {
    fold({ pose: 'half_open' });
  };
  const pressFoldOpen = (fold: (to: { pose: FoldPose } | { angle: number }) => void) => {
    fold({ pose: 'open' });
  };
  const pressScreenshot = (run: () => void) => {
    run();
  };

  const optionLabel = (entry: SimDevice) => {
    const key = canonicalUdid(entry.udid);
    const ownerIds = localDaemon ? (ownersMap?.[key]?.threadOwners ?? []) : [];
    let suffix = booted(entry) ? '' : ' (off)';
    if (booted(entry) && ownerIds.length > 0) {
      if (threadId && ownerIds.includes(threadId) && ownerIds.length === 1) {
        suffix = ' · This thread';
      } else if (ownerIds.length === 1) {
        suffix = ` · ${formatThreadTitle(ownerIds[0])}`;
      } else {
        suffix = ` · Shared (${ownerIds.length})`;
      }
    }
    return `${entry.name} · ${entry.runtime}${suffix}`;
  };

  const threadDevices = useMemo(
    () =>
      (orderedDevices ?? []).filter(
        (entry) =>
          (booted(entry) || entry.state === 'Booting') && isOwnedOrUsedByCurrentThread(entry),
      ),
    [orderedDevices, isOwnedOrUsedByCurrentThread],
  );

  const runningDevices = useMemo(
    () =>
      (orderedDevices ?? []).filter(
        (entry) => booted(entry) || entry.state === 'Booting' || stoppingUdids.includes(entry.udid),
      ),
    [orderedDevices, stoppingUdids],
  );

  useEffect(() => {
    if (!active || !showAllRunning || !localDaemon) return;
    for (const entry of runningDevices) {
      if (!(entry.udid in consentByUdid)) {
        refreshConsent(entry.udid);
      }
    }
  }, [active, showAllRunning, localDaemon, runningDevices, consentByUdid, refreshConsent]);

  const threadRunningPair = useMemo(() => {
    if (!threadId) return undefined;
    const mine = runningDevices.filter((entry) => isOwnedOrUsedByCurrentThread(entry));
    if (mine.length < 2) return undefined;
    const ios = mine.find((entry) => !isAndroidDevice(entry));
    const android = mine.find((entry) => isAndroidDevice(entry));
    return ios && android
      ? ([ios.udid, android.udid] as const)
      : ([mine[0].udid, mine[1].udid] as const);
  }, [threadId, runningDevices, isOwnedOrUsedByCurrentThread]);

  const primaryStopping = !!device && stoppingUdids.includes(device.udid);
  const primaryBooting = !!device && bootingUdids.includes(device.udid);
  const secondaryStopping = !!secondaryDevice && stoppingUdids.includes(secondaryDevice.udid);
  const secondaryBooting = !!secondaryDevice && bootingUdids.includes(secondaryDevice.udid);

  const startIcon = (
    <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
      <path
        d="M5 3.25l7.5 4.75L5 12.75z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );

  const offIcon = (
    <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
      <path
        d="M8 2.25v5M4.8 4.65a4.75 4.75 0 1 0 6.4 0"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
      />
    </svg>
  );

  const menuOwnerItems: {
    udid: string;
    name: string;
    ownerSummary: string;
    hasOwners: boolean;
    canClaim: boolean;
    canRelease: boolean;
    ownedByThisThread: boolean;
  }[] = [];
  if (localDaemon && anyConsent && isolationSupported) {
    const candidates = sideBySide ? [device, secondaryDevice] : [device];
    for (const entry of candidates) {
      if (!entry || !booted(entry)) continue;
      const key = canonicalUdid(entry.udid);
      const ownership = ownersMap?.[key];
      const entryOwners = ownership?.threadOwners ?? [];
      const entryConsent = consentByUdid[entry.udid];
      const entryIsolated =
        (entryConsent?.deviceIsolated ?? anyConsent.isolationMode === 'isolated') !== false;
      const entryBusy =
        (activityByUdid.get(key)?.length ?? 0) > 0 ||
        localAgentDevices.includes(key) ||
        Boolean(ownership?.activeThreadId) ||
        isOwnerFamilyBusy(entryOwners);
      const ownedByThisThread = Boolean(threadId && entryOwners.includes(threadId));
      const canRelease = entryOwners.length > 0 && (!entryBusy || ownedByThisThread);
      const canClaim =
        Boolean(threadId) &&
        !ownedByThisThread &&
        !entryBusy &&
        (entryOwners.length > 0 || entryIsolated);
      if (!canRelease && !canClaim && entryOwners.length === 0) continue;
      const ownerSummary =
        entryOwners.length === 0
          ? 'Unassigned'
          : ownedByThisThread
            ? 'Owned by this thread'
            : `${entryBusy ? 'In use by' : 'Owned by'} ${entryOwners
                .map((id) => formatThreadTitle(id))
                .join(', ')}${entryBusy ? '' : ' (idle)'}`;
      menuOwnerItems.push({
        udid: entry.udid,
        name: entry.name,
        ownerSummary: sideBySide ? `${entry.name} · ${ownerSummary}` : ownerSummary,
        hasOwners: entryOwners.length > 0,
        canClaim,
        canRelease,
        ownedByThisThread,
      });
    }
  }

  return (
    <div className="simulator document-body" aria-label="Simulator">
      <div className="simulator-controls">
        {!sideBySide && !showAllRunning && (
          <select
            aria-label="Device"
            value={effectiveUdid ?? ''}
            disabled={!devices?.length}
            onChange={(event) => selectSlotDevice('primary', event.target.value)}
          >
            {!orderedDevices?.length && (
              <option value="">{devices ? 'No simulators' : 'Loading…'}</option>
            )}
            {orderedDevices?.map((entry) => (
              <option key={entry.udid} value={entry.udid}>
                {optionLabel(entry)}
              </option>
            ))}
          </select>
        )}
        {!sideBySide &&
          !showAllRunning &&
          device &&
          (!booted(device) || primaryBooting) &&
          !primaryStopping && (
            <button
              type="button"
              aria-label={primaryBooting ? 'Starting' : 'Start'}
              data-tooltip={primaryBooting ? undefined : 'Start simulator'}
              disabled={primaryBooting}
              onClick={() => void bootDevice(device.udid, 'primary')}
            >
              {startIcon}
            </button>
          )}
        {(devices?.length ?? 0) >= 2 && (
          <button
            type="button"
            aria-label="Side by side"
            data-tooltip="Side by side"
            aria-pressed={sideBySide && !showAllRunning}
            onClick={toggleSideBySide}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
              <rect
                x="2"
                y="2.5"
                width="5"
                height="11"
                rx="1.2"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
              />
              <rect
                x="9"
                y="2.5"
                width="5"
                height="11"
                rx="1.2"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
              />
            </svg>
          </button>
        )}
        {(devices?.length ?? 0) > 0 && (
          <button
            type="button"
            aria-label="All running simulators"
            data-tooltip={
              runningDevices.length > 0
                ? `All running simulators (${runningDevices.length})`
                : 'All running simulators'
            }
            aria-pressed={showAllRunning}
            onClick={toggleAllRunning}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
              <circle cx="3.25" cy="4.5" r="1.1" fill="currentColor" />
              <path
                d="M6.25 4.5h7.25M6.25 8h7.25M6.25 11.5h7.25"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
              />
              <circle cx="3.25" cy="8" r="1.1" fill="currentColor" />
              <circle cx="3.25" cy="11.5" r="1.1" fill="currentColor" />
            </svg>
          </button>
        )}
        {!showAllRunning &&
          anyConsent &&
          (sideBySide || (device && (booted(device) || primaryStopping) && !primaryBooting)) && (
            <div className="simulator-menu-wrap">
              <button
                type="button"
                aria-label="Display"
                data-tooltip={
                  displayMenuOpen || (!sideBySide && primaryStopping)
                    ? undefined
                    : 'Simulator settings'
                }
                aria-expanded={displayMenuOpen}
                disabled={!sideBySide && primaryStopping}
                onClick={toggleDisplayMenu}
              >
                <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
                  <path
                    d="M2.5 5h2.75M8.75 5h4.75M2.5 11h5.75M11.75 11h1.75"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                    strokeLinecap="round"
                  />
                  <circle
                    cx="7"
                    cy="5"
                    r="1.75"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                  />
                  <circle
                    cx="10"
                    cy="11"
                    r="1.75"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                  />
                </svg>
              </button>
              {displayMenuOpen && (
                <div className="simulator-menu" role="dialog" aria-label="Simulator settings">
                  {!sideBySide && primaryConsent && effectiveUdid && (
                    <label className="simulator-menu-toggle">
                      Allow agent on this device
                      <input
                        type="checkbox"
                        aria-label="Allow agent on this device"
                        checked={primaryConsent.deviceAllowed}
                        disabled={!primaryConsent.agentToolsEnabled}
                        onChange={(event) =>
                          void allowAgentOnDevice(effectiveUdid, event.target.checked)
                        }
                      />
                    </label>
                  )}
                  <label className="simulator-menu-toggle">
                    Agent simulator tools
                    <input
                      type="checkbox"
                      aria-label="Allow agents to use simulators"
                      checked={anyConsent.agentToolsEnabled}
                      onChange={(event) => void toggleAgentTools(event.target.checked)}
                    />
                  </label>
                  {isolationSupported && (
                    <label className="simulator-menu-toggle">
                      Isolate per thread
                      <input
                        type="checkbox"
                        aria-label="Isolate simulators per thread"
                        checked={anyConsent.isolationMode === 'isolated'}
                        onChange={(event) => void toggleIsolationMode(event.target.checked)}
                      />
                    </label>
                  )}
                  {isolationSupported &&
                    !sideBySide &&
                    primaryConsent &&
                    effectiveUdid &&
                    primaryConsent.isolationMode === 'isolated' && (
                      <label className="simulator-menu-toggle">
                        Share this device
                        <input
                          type="checkbox"
                          aria-label="Share this device across threads"
                          checked={primaryConsent.deviceSharedOverride === true}
                          onChange={(event) =>
                            void toggleDeviceShared(effectiveUdid, event.target.checked)
                          }
                        />
                      </label>
                    )}
                  {menuOwnerItems.map((item) => (
                    <div key={item.udid} className="simulator-menu-row">
                      <span className="simulator-menu-owner">{item.ownerSummary}</span>
                      <span className="simulator-menu-actions">
                        {item.canClaim && (
                          <button
                            type="button"
                            aria-label={
                              item.hasOwners
                                ? `Take over ${item.name}`
                                : `Assign ${item.name} to this thread`
                            }
                            onClick={() => void claimDeviceForThread(item.udid)}
                          >
                            {item.hasOwners ? 'Take over' : 'Assign'}
                          </button>
                        )}
                        {item.canRelease && (
                          <button
                            type="button"
                            aria-label={`Release ${item.name}`}
                            onClick={() =>
                              void releaseDeviceOwner(
                                item.udid,
                                item.ownedByThisThread ? threadId : undefined,
                              )
                            }
                          >
                            Release
                          </button>
                        )}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
        {!sideBySide &&
          !showAllRunning &&
          device &&
          (booted(device) || primaryStopping) &&
          !primaryBooting && (
            <button
              type="button"
              aria-label={primaryStopping ? 'Stopping' : 'Off'}
              data-tooltip={primaryStopping ? undefined : 'Shut down device'}
              disabled={primaryStopping}
              onClick={() => void shutdownDevice(device.udid, 'primary')}
            >
              {offIcon}
            </button>
          )}
      </div>

      {!sideBySide && !showAllRunning && threadDevices.length >= 2 && (
        <div
          className="simulator-thread-devices"
          role="group"
          aria-label="This thread's simulators"
        >
          {threadDevices.map((entry) => {
            const key = canonicalUdid(entry.udid);
            const isActiveNow = (activityByUdid.get(key)?.length ?? 0) > 0;
            return (
              <button
                key={entry.udid}
                type="button"
                className="simulator-thread-pill"
                aria-pressed={effectiveUdid === entry.udid}
                onClick={() => switchThreadDevice(entry.udid)}
              >
                {isActiveNow && <span className="simulator-live-dot" aria-hidden />}
                <span>
                  {platformName(entry)} · {entry.name}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {showAllRunning ? (
        <div className="simulator-roster" role="region" aria-label="Running simulators">
          {threadRunningPair && (
            <div className="simulator-roster-header">
              <span>This thread is using multiple simulators.</span>
              <button
                type="button"
                onClick={() => watchRunningDevice(threadRunningPair[0], threadRunningPair[1])}
              >
                Watch side by side
              </button>
            </div>
          )}
          {!runningDevices.length ? (
            <p className="simulator-empty">No simulators are running right now.</p>
          ) : (
            runningDevices.map((entry) => {
              const key = canonicalUdid(entry.udid);
              const ownership = localDaemon ? ownersMap?.[key] : undefined;
              const ownerIds = ownership?.threadOwners ?? [];
              const activeCalls = activityByUdid.get(key) ?? [];
              const ownerBusy =
                activeCalls.length > 0 ||
                Boolean(ownership?.activeThreadId) ||
                isOwnerFamilyBusy(ownerIds) ||
                localAgentDevices.includes(key);
              const entryConsent = consentByUdid[entry.udid];
              const isIsolated =
                (entryConsent?.deviceIsolated ??
                  (anyConsent?.isolationMode ?? 'isolated') === 'isolated') !== false;
              const isStopping = stoppingUdids.includes(entry.udid);
              return (
                <div key={entry.udid} className="simulator-roster-row">
                  <div className="simulator-roster-meta">
                    <div className="simulator-roster-title">
                      <span className="simulator-badge">{platformName(entry)}</span>
                      <span>
                        {entry.name} · {entry.runtime}
                      </span>
                      {localDaemon && isolationSupported && (
                        <span className="simulator-badge">
                          {isIsolated ? 'Isolated' : 'Shared'}
                        </span>
                      )}
                      {localDaemon && ownerIds.length > 0 && (
                        <span
                          className={`simulator-badge${ownerBusy ? ' simulator-badge-active' : ''}`}
                        >
                          {ownerBusy ? 'In use' : 'Idle lease'}
                        </span>
                      )}
                    </div>
                    <div className="simulator-roster-threads">
                      <span>
                        Owner:{' '}
                        {ownerIds.length > 0
                          ? ownerIds.map((ownerId, idx) => (
                              <span key={ownerId}>
                                {idx > 0 ? ', ' : ''}
                                <button
                                  type="button"
                                  className="simulator-thread-link"
                                  onClick={() => openOwnerThread(ownerId)}
                                >
                                  {formatThreadTitle(ownerId, true)}
                                  {ownerId === threadId ? ' (this thread)' : ''}
                                </button>
                              </span>
                            ))
                          : 'Unassigned'}
                      </span>
                      {activeCalls.length > 0 ? (
                        <span className="simulator-badge simulator-badge-active">
                          Using now:{' '}
                          {activeCalls.map((call, idx) => (
                            <span key={`${call.threadId}-${call.action}`}>
                              {idx > 0 ? ', ' : ''}
                              <button
                                type="button"
                                className="simulator-thread-link"
                                onClick={() => openOwnerThread(call.threadId)}
                              >
                                {formatThreadTitle(call.threadId)}
                              </button>{' '}
                              ({call.action})
                            </span>
                          ))}
                        </span>
                      ) : (
                        localAgentDevices.includes(key) && (
                          <span className="simulator-badge simulator-badge-active">
                            Agent active
                          </span>
                        )
                      )}
                    </div>
                  </div>
                  <div className="simulator-roster-actions">
                    <button
                      type="button"
                      disabled={isStopping}
                      onClick={() => watchRunningDevice(entry.udid)}
                    >
                      Watch
                    </button>
                    {localDaemon &&
                      isolationSupported &&
                      Boolean(threadId) &&
                      !ownerBusy &&
                      !ownerIds.includes(threadId!) && (
                        <button
                          type="button"
                          disabled={isStopping}
                          onClick={() => void claimDeviceForThread(entry.udid)}
                        >
                          {ownerIds.length > 0 ? 'Take over' : 'Assign'}
                        </button>
                      )}
                    {localDaemon &&
                      isolationSupported &&
                      ownerIds.length > 0 &&
                      (!ownerBusy || Boolean(threadId && ownerIds.includes(threadId))) && (
                        <button
                          type="button"
                          disabled={isStopping}
                          onClick={() =>
                            void releaseDeviceOwner(
                              entry.udid,
                              threadId && ownerIds.includes(threadId) ? threadId : undefined,
                            )
                          }
                        >
                          Release
                        </button>
                      )}
                    <button
                      type="button"
                      disabled={isStopping}
                      onClick={() => void shutdownDevice(entry.udid)}
                    >
                      {isStopping ? 'Stopping' : 'Off'}
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </div>
      ) : sideBySide ? (
        <div className="simulator-split">
          {(
            [
              {
                slot: 'primary' as const,
                label: 'Primary device',
                selectedUdid: effectiveUdid,
                otherUdid: effectiveSecondaryUdid,
                slotDevice: device,
                slotConsent: primaryConsent,
                slotStopping: primaryStopping,
                slotBooting: primaryBooting,
              },
              {
                slot: 'secondary' as const,
                label: 'Secondary device',
                selectedUdid: effectiveSecondaryUdid,
                otherUdid: effectiveUdid,
                slotDevice: secondaryDevice,
                slotConsent: secondaryConsent,
                slotStopping: secondaryStopping,
                slotBooting: secondaryBooting,
              },
            ] as const
          ).map((col) => {
            const key = col.slotDevice ? canonicalUdid(col.slotDevice.udid) : undefined;
            const ownership = key && localDaemon ? ownersMap?.[key] : undefined;
            const ownerIds = ownership?.threadOwners ?? [];
            const activeCalls = key ? (activityByUdid.get(key) ?? []) : [];
            const legacyAgentUsing = Boolean(key && localAgentDevices.includes(key));
            const ownerBusy =
              activeCalls.length > 0 ||
              legacyAgentUsing ||
              Boolean(ownership?.activeThreadId) ||
              isOwnerFamilyBusy(ownerIds);
            return (
              <div key={col.slot} className="simulator-column" data-slot={col.slot}>
                <div className="simulator-column-controls">
                  <select
                    aria-label={col.label}
                    value={col.selectedUdid ?? ''}
                    disabled={!devices?.length}
                    onChange={(event) => selectSlotDevice(col.slot, event.target.value)}
                  >
                    {!orderedDevices?.length && (
                      <option value="">{devices ? 'No simulators' : 'Loading…'}</option>
                    )}
                    {orderedDevices?.map((entry) => (
                      <option
                        key={entry.udid}
                        value={entry.udid}
                        disabled={entry.udid === col.otherUdid}
                      >
                        {platformName(entry)} · {optionLabel(entry)}
                      </option>
                    ))}
                  </select>
                  {col.slotDevice &&
                    (!booted(col.slotDevice) || col.slotBooting) &&
                    !col.slotStopping && (
                      <button
                        type="button"
                        aria-label={col.slotBooting ? 'Starting' : 'Start'}
                        data-tooltip={col.slotBooting ? undefined : 'Start simulator'}
                        disabled={col.slotBooting}
                        onClick={() => void bootDevice(col.slotDevice!.udid, col.slot)}
                      >
                        {startIcon}
                      </button>
                    )}
                  {col.slotDevice &&
                    (booted(col.slotDevice) || col.slotStopping) &&
                    !col.slotBooting && (
                      <button
                        type="button"
                        aria-label={col.slotStopping ? 'Stopping' : 'Off'}
                        data-tooltip={col.slotStopping ? undefined : 'Shut down device'}
                        disabled={col.slotStopping}
                        onClick={() => void shutdownDevice(col.slotDevice!.udid, col.slot)}
                      >
                        {offIcon}
                      </button>
                    )}
                </div>
                <SimulatorViewport
                  slot={col.slot}
                  active={active}
                  device={col.slotDevice}
                  devicesLoaded={Boolean(devices)}
                  hasAnyDevices={Boolean(devices?.length)}
                  booting={col.slotBooting}
                  stopping={col.slotStopping}
                  onSlotAttached={onSlotAttached}
                  reopen={reopenBySlot[col.slot]}
                  maxWidth={SIDE_BY_SIDE_MAX_WIDTH}
                  localDaemon={localDaemon}
                  consent={col.slotConsent}
                  ownerIds={ownerIds}
                  ownerBusy={ownerBusy}
                  activeCalls={activeCalls}
                  legacyAgentUsing={legacyAgentUsing}
                  currentThreadId={threadId}
                  formatThreadTitle={formatThreadTitle}
                  hingeOverride={col.selectedUdid ? hinges[col.selectedUdid] : undefined}
                  setHinge={setDeviceHinge}
                  clearHinge={clearHinge}
                  onAllowAgent={(target, allowed) => void allowAgentOnDevice(target, allowed)}
                  onToggleAgentTools={(enabled) => void toggleAgentTools(enabled)}
                  onOpenThread={openOwnerThread}
                  onPressBack={pressBack}
                  onPressHome={pressHome}
                  onPressLock={pressLock}
                  onPressRotate={pressRotate}
                  onToggleFoldMenu={pressFoldMenu}
                  onFoldClosed={pressFoldClosed}
                  onFoldHalf={pressFoldHalf}
                  onFoldOpen={pressFoldOpen}
                  onSaveScreenshot={pressScreenshot}
                />
              </div>
            );
          })}
        </div>
      ) : (
        <SimulatorViewport
          slot="primary"
          active={active}
          device={device}
          devicesLoaded={Boolean(devices)}
          hasAnyDevices={Boolean(devices?.length)}
          booting={primaryBooting}
          stopping={primaryStopping}
          onSlotAttached={onSlotAttached}
          reopen={reopenBySlot.primary}
          maxWidth={STREAM_MAX_WIDTH}
          localDaemon={localDaemon}
          consent={primaryConsent}
          ownerIds={
            device && localDaemon
              ? (ownersMap?.[canonicalUdid(device.udid)]?.threadOwners ?? [])
              : []
          }
          ownerBusy={Boolean(
            device &&
            localDaemon &&
            ((activityByUdid.get(canonicalUdid(device.udid))?.length ?? 0) > 0 ||
              localAgentDevices.includes(canonicalUdid(device.udid)) ||
              Boolean(ownersMap?.[canonicalUdid(device.udid)]?.activeThreadId) ||
              isOwnerFamilyBusy(ownersMap?.[canonicalUdid(device.udid)]?.threadOwners ?? [])),
          )}
          activeCalls={device ? (activityByUdid.get(canonicalUdid(device.udid)) ?? []) : []}
          legacyAgentUsing={Boolean(
            device && localAgentDevices.includes(canonicalUdid(device.udid)),
          )}
          currentThreadId={threadId}
          formatThreadTitle={formatThreadTitle}
          hingeOverride={effectiveUdid ? hinges[effectiveUdid] : undefined}
          setHinge={setDeviceHinge}
          clearHinge={clearHinge}
          onAllowAgent={(target, allowed) => void allowAgentOnDevice(target, allowed)}
          onToggleAgentTools={(enabled) => void toggleAgentTools(enabled)}
          onOpenThread={openOwnerThread}
          onPressBack={pressBack}
          onPressHome={pressHome}
          onPressLock={pressLock}
          onPressRotate={pressRotate}
          onToggleFoldMenu={pressFoldMenu}
          onFoldClosed={pressFoldClosed}
          onFoldHalf={pressFoldHalf}
          onFoldOpen={pressFoldOpen}
          onSaveScreenshot={pressScreenshot}
        />
      )}
    </div>
  );
}
