import { $, $$, browser } from '@wdio/globals';

/** Unfolds the dock of open decisions and returns its rows once `count` show. */
export async function dockRows(count = 1) {
  const heading = $('.decision-dock .dock-heading');
  await heading.waitForDisplayed();
  if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
  await browser.waitUntil(
    async () => (await $$('.decision-dock [data-decision]')).length === count,
  );
  return $$('.decision-dock [data-decision]');
}

/** Opens the decision `id`, or the first one, in the dock and returns its card. */
export async function openDecision(id) {
  const heading = $('.decision-dock .dock-heading');
  await heading.waitForDisplayed();
  if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
  const row = $(id ? `.decision-dock [data-decision="${id}"]` : '.decision-dock [data-decision]');
  await row.waitForExist();
  if ((await row.getAttribute('data-open')) === null) await row.$('.dock-question').click();
  const card = row.$('.question-card');
  await card.$('form').waitForDisplayed();
  return card;
}
