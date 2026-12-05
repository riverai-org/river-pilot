import { useContext, useEffect, useLayoutEffect, useMemo, useRef } from 'react';
import { OpenBrowserTab, OpenRiverPilotLink, OpenThread, OpenWarp } from './hooks';
import { NavigationContext, type Location } from './navigation';
import type { LinkOpeners } from './openLink';
import { currentPlanReference, resolvePlanReference } from './planStore';
import type { PlanSummary } from './types';

function openPlanInOwner(
  openThread: (id: string, destination?: Partial<Location>) => void,
  plan: PlanSummary,
) {
  openThread(plan.threadId, {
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
 * (`OpenThread`, `OpenWarp`, `OpenRiverPilotLink`, `OpenBrowserTab`) plus an
 * optional `openDocument` handler. `plan:` / `brief:` / `artifact:` references
 * use the shared plan index synchronously when settled and current, refresh it
 * on demand otherwise, and drop stale completions if the surface unmounts,
 * becomes inactive, navigates elsewhere, or another link supersedes them.
 */
export function useLinkOpeners(openDocument?: (path: string) => void, active = true): LinkOpeners {
  const openThread = useContext(OpenThread);
  const openWarp = useContext(OpenWarp);
  const openRiverPilotLink = useContext(OpenRiverPilotLink);
  const openBrowserTab = useContext(OpenBrowserTab);
  const navigation = useContext(NavigationContext);
  const latestOpenThread = useRef(openThread);
  const latestNavigation = useRef(navigation);
  const isActive = useRef(active);
  const mounted = useRef(true);
  const ticketRef = useRef(0);
  useLayoutEffect(() => {
    latestOpenThread.current = openThread;
    latestNavigation.current = navigation;
    isActive.current = active;
    if (!active) ticketRef.current += 1;
  }, [openThread, navigation, active]);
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
      openPlan: openThread
        ? async (reference) => {
            if (!isActive.current) return;
            const ticket = ++ticketRef.current;
            const startEntry = latestNavigation.current?.history.getState().current;
            const cached = currentPlanReference(reference);
            if (cached) {
              openPlanInOwner(openThread, cached);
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
            const open = latestOpenThread.current;
            if (open) openPlanInOwner(open, plan);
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
  }, [openDocument, openThread, openWarp, openRiverPilotLink, openBrowserTab]);
}
