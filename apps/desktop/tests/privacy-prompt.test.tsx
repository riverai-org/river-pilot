// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { PrivacyPrompt, PrivacySettings, promptUpdates } from '../src/PrivacySettings';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const prompt = () => container.querySelector('[aria-label="Updates"]');
const boxes = () => [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
const labels = () => [...container.querySelectorAll('label.check span')].map((s) => s.textContent);

it('offers automatic update checks only in a self-updating build until answered', () => {
  expect(promptUpdates(true, { automatic: true })).toBe(true);
  expect(promptUpdates(true, { automatic: false })).toBe(false);
  expect(promptUpdates(true, { automatic: true, asked: true })).toBeUndefined();
  expect(promptUpdates(false, { automatic: true })).toBeUndefined();
  expect(promptUpdates(true, undefined)).toBeUndefined();
});

it('shows nothing when updates are not asked or while build status is unknown', async () => {
  const answer = vi.fn(async () => {});
  await act(async () => root.render(<PrivacyPrompt updates={undefined} answer={answer} />));
  expect(prompt()).toBeNull();

  await act(async () =>
    root.render(<PrivacyPrompt known={false} updates={true} answer={answer} />),
  );
  expect(prompt()).toBeNull();
});

it('asks about automatic update checks without any telemetry or usage opt-ins', async () => {
  const answer = vi.fn(async () => {});
  await act(async () => root.render(<PrivacyPrompt updates={true} answer={answer} />));
  expect(prompt()).not.toBeNull();
  expect(labels()).toEqual(['Check for updates automatically']);
  expect(boxes().map((box) => box.checked)).toEqual([true]);
  expect(prompt()!.textContent).not.toMatch(/Mixpanel|telemetry|usage analytics/i);

  await act(async () => boxes()[0].click());
  expect(boxes()[0].checked).toBe(false);
  await act(async () => container.querySelector<HTMLButtonElement>('button.primary')!.click());
  expect(answer).toHaveBeenCalledWith(false);
  expect(prompt()).toBeNull();
});

it('shows PrivacySettings with Updates and data disclosures but no telemetry controls', async () => {
  const go = vi.fn();
  await act(async () =>
    root.render(
      <PrivacySettings
        updates={{ automatic: true }}
        selfUpdating={true}
        configPath="/home/ada/.config/river-pilot/config.toml"
        archiveDirectory=""
        check={(_path, current, label) => (
          <label className="check">
            <input type="checkbox" checked={current} readOnly />
            <span>{label}</span>
          </label>
        )}
        go={go}
      />,
    ),
  );
  expect(labels()).toEqual(['Check for updates automatically']);
  expect(container.textContent).not.toMatch(/Mixpanel|telemetry|usage analytics|Usage data/i);
});
