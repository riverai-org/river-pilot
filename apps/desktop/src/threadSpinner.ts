import { createContext, useCallback, useContext } from 'react';

/** Whether open-task spinners in this Markdown block are live (thread currently working). */
export const LiveTasks = createContext(false);
/** Whether spinners inside this subtree are visible on screen (e.g. false inside a closed tooltip). */
export const SpinnersActive = createContext(true);

interface Registration {
  observe: boolean;
  target: Element;
}

const registrations = new Map<Element, Registration>();
const targetToElements = new Map<Element, Set<Element>>();
let offscreenTargets = new WeakSet<Element>();

let observer: IntersectionObserver | undefined;
let listening = false;
let motionQuery: MediaQueryList | undefined;

function reducedMotion(): boolean {
  if (!motionQuery && typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  }
  return motionQuery?.matches ?? false;
}

function hidden(): boolean {
  return typeof document !== 'undefined' && Boolean(document.hidden);
}

function observeTarget(element: Element): Element {
  if (typeof SVGElement !== 'undefined' && element instanceof SVGElement) {
    return element.closest('.thread-indicator') ?? element.ownerSVGElement ?? element;
  }
  return element;
}

function isPaused(registration: Registration): boolean {
  return hidden() || (registration.observe && offscreenTargets.has(registration.target));
}

function syncAnimationPhase(element: Element, registration: Registration) {
  if (typeof element.getAnimations !== 'function' || isPaused(registration)) return;
  queueMicrotask(() => {
    const current = registrations.get(element);
    if (!current || reducedMotion() || isPaused(current)) return;
    for (const animation of element.getAnimations()) {
      if (
        (animation as CSSAnimation).animationName === 'spinner-turn' &&
        animation.playState === 'running'
      ) {
        animation.startTime = 0;
      }
    }
  });
}

function syncPaused(element: Element, registration: Registration) {
  if (isPaused(registration)) {
    element.setAttribute('data-spinner-paused', 'true');
  } else {
    const wasPaused = element.hasAttribute('data-spinner-paused');
    element.removeAttribute('data-spinner-paused');
    if (wasPaused) syncAnimationPhase(element, registration);
  }
}

function activateElement(element: Element, registration: Registration) {
  element.setAttribute('data-spinning', 'true');
  if (isPaused(registration)) {
    element.setAttribute('data-spinner-paused', 'true');
  } else {
    element.removeAttribute('data-spinner-paused');
    syncAnimationPhase(element, registration);
  }
}

function clearElement(element: Element) {
  element.removeAttribute('data-spinning');
  element.removeAttribute('data-spinner-paused');
}

function ensureObserver(): IntersectionObserver | undefined {
  if (observer || typeof IntersectionObserver !== 'function') return observer;
  observer = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const elements = targetToElements.get(entry.target);
      if (!elements) continue;
      if (entry.isIntersecting) offscreenTargets.delete(entry.target);
      else offscreenTargets.add(entry.target);
      for (const element of elements) {
        const registration = registrations.get(element);
        if (registration && !reducedMotion()) {
          syncPaused(element, registration);
        }
      }
    }
  });
  return observer;
}

function disconnectObserver() {
  if (!observer) return;
  observer.disconnect();
  observer = undefined;
  offscreenTargets = new WeakSet();
}

function onVisibilityChange() {
  if (reducedMotion()) return;
  for (const [element, registration] of registrations) {
    syncPaused(element, registration);
  }
}

function onMotionChange() {
  if (reducedMotion()) {
    disconnectObserver();
    for (const element of registrations.keys()) clearElement(element);
    return;
  }
  for (const [element, registration] of registrations) {
    activateElement(element, registration);
  }
  if (targetToElements.size > 0) {
    const io = ensureObserver();
    if (io) {
      for (const target of targetToElements.keys()) io.observe(target);
    }
  }
}

function attachListeners() {
  if (listening) return;
  listening = true;
  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    document.addEventListener('visibilitychange', onVisibilityChange);
  }
  // Initialize the media query while active so runtime reduced-motion toggles are observed.
  reducedMotion();
  motionQuery?.addEventListener?.('change', onMotionChange);
}

function detachListeners() {
  if (!listening) return;
  listening = false;
  if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
    document.removeEventListener('visibilitychange', onVisibilityChange);
  }
  motionQuery?.removeEventListener?.('change', onMotionChange);
  motionQuery = undefined;
}

function register(element: Element, observe: boolean): () => void {
  if (registrations.has(element)) return () => {};
  const target = observe ? observeTarget(element) : element;
  const registration: Registration = { observe, target };
  registrations.set(element, registration);
  let isNewTarget = false;
  if (observe) {
    let bucket = targetToElements.get(target);
    if (!bucket) {
      bucket = new Set();
      targetToElements.set(target, bucket);
      isNewTarget = true;
    }
    bucket.add(element);
  }
  attachListeners();
  if (!reducedMotion()) {
    activateElement(element, registration);
    if (observe && isNewTarget) {
      ensureObserver()?.observe(target);
    }
  }
  let removed = false;
  return () => {
    if (removed) return;
    removed = true;
    registrations.delete(element);
    clearElement(element);
    if (observe) {
      const currentBucket = targetToElements.get(target);
      if (currentBucket) {
        currentBucket.delete(element);
        if (currentBucket.size === 0) {
          targetToElements.delete(target);
          offscreenTargets.delete(target);
          observer?.unobserve?.(target);
        }
      }
      if (targetToElements.size === 0) disconnectObserver();
    }
    if (registrations.size === 0) {
      disconnectObserver();
      detachListeners();
    }
  };
}

/**
 * Registers an active sidebar thread spinner (`<svg>`) for CSS
 * `transform: rotate()` animation synchronized to the document timeline.
 * Pauses off-screen via `IntersectionObserver` and when the document is hidden.
 */
export function registerThreadSpinner(element: Element): () => void {
  return register(element, true);
}

/**
 * Registers an active rotating border spinner (`HTMLElement`) for CSS
 * `transform: rotate()` animation synchronized to the document timeline.
 * Pauses when the document is hidden.
 */
export function registerSpinner(element: HTMLElement): () => void {
  return register(element, false);
}

/** Ref callback that registers a sidebar thread arc while `active` is true. */
export function useThreadSpinner(active: boolean) {
  const enabled = useContext(SpinnersActive) && active;
  return useCallback(
    (element: Element | null) => {
      if (!enabled || !element) return;
      return registerThreadSpinner(element);
    },
    [enabled],
  );
}

/** Ref callback that registers a rotating border spinner while `active` is true. */
export function useSpinner(active = true) {
  const enabled = useContext(SpinnersActive) && active;
  return useCallback(
    (element: HTMLElement | null) => {
      if (!enabled || !element) return;
      return registerSpinner(element);
    },
    [enabled],
  );
}

/**
 * Mirrors `document.hidden` onto `data-window-hidden` on the root element so
 * CSS can pause ambient animations (shimmers, dots, syncing badges) whenever
 * the window is hidden or occluded.
 */
export function trackWindowVisibility(): () => void {
  if (typeof document === 'undefined') return () => {};
  const sync = () => {
    if (document.hidden) document.documentElement.dataset.windowHidden = 'true';
    else delete document.documentElement.dataset.windowHidden;
  };
  sync();
  document.addEventListener('visibilitychange', sync);
  return () => {
    document.removeEventListener('visibilitychange', sync);
    delete document.documentElement.dataset.windowHidden;
  };
}
