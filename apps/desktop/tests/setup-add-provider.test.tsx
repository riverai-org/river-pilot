// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { AddProviderProps } from '../src/AddProvider';
import type { ChatgptAccount } from '../src/ChatgptControls';
import { SetupAddProvider } from '../src/SetupAddProvider';
import { defaultConfig, type Config, type ProviderConfig, type ProviderPreset } from '../src/types';

/** What the wizard hands the sheet, read where the sheet would be. */
let sheet: AddProviderProps | undefined;
vi.mock('../src/AddProvider', () => ({
  AddProvider: (props: AddProviderProps) => {
    sheet = props;
    return null;
  },
}));
vi.mock('../src/model-catalog', () => ({
  useModelCatalog: () => ({ refreshing: false, error: '', refetch: async () => {} }),
}));

const provider = (id: string): ProviderConfig => ({
  id,
  name: id,
  api: 'responses',
  baseUrl: `https://${id}.example/v1`,
  auth: 'bearer',
  credential: `env:${id.toUpperCase()}_API_KEY`,
});
const keyed: ProviderPreset = {
  id: 'keyed',
  name: 'Keyed',
  description: 'A provider you bring a key for.',
  connect: 'key',
  default: true,
  order: 2,
  providers: [provider('keyed')],
};

let container: HTMLDivElement;
let root: Root;
const config: Config = { ...defaultConfig, providers: [provider('first')], signIns: {} };
const setUp = vi.fn<(patch: Record<string, unknown>) => Promise<void>>();
const close = vi.fn();
const fail = vi.fn();

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sheet = undefined;
  setUp.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () =>
    root.render(
      <SetupAddProvider
        config={config}
        presets={[keyed]}
        chatgpt={{} as ChatgptAccount}
        setUp={setUp}
        close={close}
        fail={fail}
      />,
    ),
  );
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('shows "Add provider" over the wizard, fed from the configuration as it stands', () => {
  expect(sheet!.presets).toEqual([keyed]);
  expect(sheet!.providers).toEqual(config.providers);
  expect(sheet!.signIns).toEqual({});
});

it('saves what the sheet adds after the providers there are, its sign-in with it', async () => {
  const signIn = { name: 'Hosted', issuer: 'https://auth.example.com', clientId: 'river-pilot' };
  await expect(sheet!.add([provider('added')])).resolves.toBe(true);
  expect(setUp).toHaveBeenLastCalledWith({ providers: [provider('first'), provider('added')] });
  await expect(
    sheet!.add([provider('hosted')], { account: 'hosted', config: signIn }),
  ).resolves.toBe(true);
  expect(setUp).toHaveBeenLastCalledWith({
    signIns: { hosted: signIn },
    providers: [provider('first'), provider('hosted')],
  });
  // What it takes back goes by id, and nothing else with it.
  await expect(sheet!.remove(['first'])).resolves.toBe(true);
  expect(setUp).toHaveBeenLastCalledWith({ providers: [] });
});

it('reports a save that fails and says it did not save', async () => {
  const refused = new Error('The host refused the settings.');
  setUp.mockRejectedValueOnce(refused);
  await expect(sheet!.add([provider('added')])).resolves.toBe(false);
  expect(fail).toHaveBeenCalledExactlyOnceWith(refused);
});

it('closes on what was added, having no provider list of its own to show it in', () => {
  sheet!.show('added');
  expect(close).toHaveBeenCalledOnce();
});
