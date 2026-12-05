import { expect, it } from 'vitest';
import { addAppNotice } from '../src/NoticeCards';

it('keeps one card per title for what the app raised, under an id only the window holds', () => {
  const raised = { title: 'The river-pilot command opens another app', text: 'Delete it.' };
  const once = addAppNotice([], raised);
  expect(once).toEqual([{ id: `app:${raised.title}`, ...raised }]);
  expect(addAppNotice(once, raised)).toBe(once);
  expect(addAppNotice(once, { title: 'Another', text: 'x' })).toHaveLength(2);
});
