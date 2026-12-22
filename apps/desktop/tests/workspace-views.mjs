import { $, $$, browser } from '@wdio/globals';

/**
 * Opens a workspace view as a person would: shows the pane if it is closed, then picks the view
 * from the empty pane's rows or the strip's Views menu. Tabs already in the chat's place are an
 * open pane: in a wide window the title bar's Show right pane would move them to a sidebar.
 */
export async function openView(label) {
  const row = $(`.workspace-empty button[aria-label="${label}"]`);
  const chooser = $('button[aria-label="Views"]');
  const show = $('button[aria-label="Show right pane"]');
  if (
    !(await row.isDisplayed()) &&
    !(await chooser.isDisplayed()) &&
    (await show.isExisting()) &&
    (await show.isEnabled())
  ) {
    await show.click();
    await $('.document-pane[data-sliding]').waitForExist({
      reverse: true,
      timeoutMsg: 'the workspace pane never finished sliding into place',
    });
  }
  await browser.waitUntil(async () => (await row.isDisplayed()) || (await chooser.isDisplayed()), {
    timeoutMsg: `neither the empty pane nor the Views menu offers ${label}`,
  });
  if (await row.isDisplayed()) {
    await row.click();
    return;
  }
  await chooser.click();
  const items = () => $$('[role="menu"][aria-label="Views"] [role="menuitem"]');
  await browser.waitUntil(async () => (await items()).length > 0, {
    timeoutMsg: 'the Views menu never opened',
  });
  for (const item of await items())
    if ((await item.getText()).startsWith(label)) {
      await item.click();
      return;
    }
  throw new Error(`the Views menu has no ${label}`);
}
