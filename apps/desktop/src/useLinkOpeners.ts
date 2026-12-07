import { useContext, useEffect, useLayoutEffect, useMemo, useRef } from 'react';
import { OpenBrief, OpenBrowserTab, OpenRiverPilotLink, OpenThread, OpenWarp } from './hooks';
import { NavigationContext, type Location } from './navigation';
import type { LinkOpeners } from './openLink';
import { currentPlanReference, resolvePlanReference } from './planStore';
import type { PlanSummary } from './types';

function openResolvedPlan(
  plan: PlanSummary,
  openThread: ((id: string, destination?: Partial<Location>) => void) | undefined,
  openBrief: ((brief: PlanSummary) => void) | undefined,
) {
  if (plan.kind === 'brief' && openBrief) {
    openBrief(plan);
    return;
  }
  openThread?.(plan.threadId, {
    document: {
      id: `plan:${plan.id}`,
      kind: 'plan',
      threadId: plan.threadId,
      artifactId: plan.id,
      artifactKind: plan.kind,
    },
  });
}

/**
 * Builds the full in-app `LinkOpeners` from the surface's navigation contexts
 * (`OpenThread`, `OpenBrief`, `OpenWarp`, `OpenRiverPilotLink`, `OpenBrowserTab`)
 * plus an optional `openDocument` handler. `plan:` / `brief:` / `artifact:`
 * references use the shared plan index synchronously when settled and current,
 * refresh it on demand otherwise, and drop stale completions if the surface
 * unmounts, becomes inactive, navigates elsewhere, or another link supersedes
 * them. Resolved briefs open in the workspace side pane via `OpenBrief` without
 * jumping the active thread to the brief's owner.
 */
export function useLinkOpeners(openDocument?: (path: string) => void, active = true): LinkOpeners {
  const openThread = useContext(OpenThread);
  const openBrief = useContext(OpenBrief);
  const openWarp = useContext(OpenWarp);
  const openRiverPilotLink = useContext(OpenRiverPilotLink);
  const openBrowserTab = useContext(OpenBrowserTab);
  const navigation = useContext(NavigationContext);
  const latestOpenThread = useRef(openThread);
  const latestOpenBrief = useRef(openBrief);
  const latestNavigation = useRef(navigation);
  const isActive = useRef(active);
  const mounted = useRef(true);
  const ticketRef = useRef(0);
  useLayoutEffect(() => {
    latestOpenThread.current = openThread;
    latestOpenBrief.current = openBrief;
    latestNavigation.current = navigation;
    isActive.current = active;
    if (!active) ticketRef.current += 1;
  }, [openThread, openBrief, navigation, active]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      ticketRef.current += 1;
    };
  }, []);

  return useMemo<LinkOpeners>(() => {
    const supersede = () => {
      ticketRef.current += 1;
    };
    return {
      openDocument: openDocument
        ? (path) => {
            supersede();
            openDocument(path);
          }
        : undefined,
      openThread: openThread
        ? (id) => {
            supersede();
            openThread(id);
          }
        : undefined,
      openPlan:
        openThread || openBrief
          ? async (reference) => {
              if (!isActive.current) return;
              const ticket = ++ticketRef.current;
              const startEntry = latestNavigation.current?.history.getState().current;
              const cached = currentPlanReference(reference);
              if (cached) {
                openResolvedPlan(cached, latestOpenThread.current, latestOpenBrief.current);
                return;
              }
              const stale = () =>
                !mounted.current ||
                !isActive.current ||
                ticket !== ticketRef.current ||
                latestNavigation.current?.history.getState().current !== startEntry;
              let plan: PlanSummary | undefined;
              try {
                plan = await resolvePlanReference(reference, stale);
              } catch (error) {
                if (stale()) return;
                throw error;
              }
              if (stale() || !plan) return;
              openResolvedPlan(plan, latestOpenThread.current, latestOpenBrief.current);
            }
          : undefined,
      openWarp: openWarp
        ? (id) => {
            supersede();
            openWarp(id);
          }
        : undefined,
      openRiverPilotLink: openRiverPilotLink
        ? (url) => {
            supersede();
            openRiverPilotLink(url);
          }
        : undefined,
      openBrowserTab: openBrowserTab
        ? (url) => {
            supersede();
            return openBrowserTab(url);
          }
        : undefined,
    };
  }, [openDocument, openThread, openBrief, openWarp, openRiverPilotLink, openBrowserTab]);
}
