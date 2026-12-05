import { storedPreference } from './storedPreference';

/**
 * This Mac's choice of whether the thread that acts for the user keeps its
 * latest report over the message box.
 */
const placement = storedPreference('river-pilot-decision-placement', (saved) =>
  saved === 'composer' ? 'composer' : 'transcript',
);

export const useReportOverComposer = () => placement.use() === 'composer';

export function setReportOverComposer(over: boolean) {
  placement.set(over ? 'composer' : 'transcript');
}
