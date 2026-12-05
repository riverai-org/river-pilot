/**
 * A picture a build may carry beside this file and need not, in `local/`,
 * which is not in the repository: the build's mark. The window keeps it out of
 * sight, for whoever finds it (`egg.ts`).
 */
const marks = import.meta.glob<string>('./local/title.{png,webp}', {
  eager: true,
  query: '?url',
  import: 'default',
});
export const MARK_URL = Object.values(marks)[0];
