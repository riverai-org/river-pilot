import { expect, it } from 'vitest';
import {
  accountLabels,
  fromPreset,
  presetAccount,
  presetNames,
  presetSignIn,
} from '../src/ProviderSettings';
import type { ProviderConfig, ProviderPreset } from '../src/types';

const provider = (id: string, name: string): ProviderConfig => ({
  id,
  name,
  preset: 'svc',
  api: 'responses',
  baseUrl: 'https://svc.example/v1',
  credential: 'env:SVC_KEY',
});

const svc: ProviderPreset = {
  id: 'svc',
  name: 'Svc',
  description: 'A service on two wire APIs.',
  connect: 'key',
  default: false,
  order: 1,
  providers: [
    provider('svc', 'Svc'),
    { ...provider('svc-messages', 'Svc · Messages'), api: 'messages' },
  ],
};

it('numbers a preset’s names together, with the first number free for all of them', () => {
  expect(presetNames(['Svc', 'Svc · Messages'], [])).toEqual(['Svc', 'Svc · Messages']);
  expect(presetNames(['Svc', 'Svc · Messages'], ['Svc'])).toEqual(['Svc 2', 'Svc · Messages 2']);
  expect(presetNames(['Svc', 'Svc · Messages'], ['Svc', 'Svc · Messages 2'])).toEqual([
    'Svc 3',
    'Svc · Messages 3',
  ]);
  // A provider with no name shows its id, which is unique already.
  expect(presetNames([''], [''])).toEqual(['']);
});

it('adds a preset beside the providers there are, under ids and names of its own', () => {
  const first = fromPreset(svc, [], {});
  expect(first.map(({ id, name }) => [id, name])).toEqual([
    ['svc', 'Svc'],
    ['svc-messages', 'Svc · Messages'],
  ]);
  const second = fromPreset(svc, first, { key: 'sk-second' });
  expect(second.map(({ id, name, credential }) => [id, name, credential])).toEqual([
    ['svc-2', 'Svc 2', 'token:sk-second'],
    ['svc-messages-2', 'Svc · Messages 2', 'token:sk-second'],
  ]);
  // A name given applies to a one-provider preset only.
  expect(fromPreset(svc, first, { name: 'Work' }).map(({ name }) => name)).toEqual([
    'Svc 2',
    'Svc · Messages 2',
  ]);
  const one = { ...svc, providers: [svc.providers[0]] };
  expect(fromPreset(one, first, { name: 'Work' }).map(({ id, name }) => [id, name])).toEqual([
    ['svc-2', 'Work'],
  ]);
});

it('adds a sign-in preset again on a new account, and ChatGPT’s on its one account', () => {
  const signIn = { name: 'Svc', issuer: 'https://auth.example/svc', clientId: 'river-pilot' };
  const signed: ProviderPreset = {
    ...svc,
    connect: 'sign-in',
    signIn: 'svc',
    oauth: signIn,
    providers: svc.providers.map((template) => ({ ...template, credential: 'session:svc' })),
  };
  const fresh = () => '1a2b3c4d';
  // The preset's own account while no provider uses it, as it is.
  expect(presetAccount(signed, [], fresh)).toBe('svc');
  expect(presetSignIn(signed, 'svc', 'Svc')).toBe(signIn);
  const first = fromPreset(signed, [], { account: 'svc' });
  // In use, an account no name has had, which the host holds no tokens for,
  // named as its first provider is.
  expect(presetAccount(signed, first, fresh)).toBe('svc-1a2b3c4d');
  const second = fromPreset(signed, first, { account: 'svc-1a2b3c4d' });
  expect(second.map(({ id, name, credential }) => [id, name, credential])).toEqual([
    ['svc-2', 'Svc 2', 'session:svc-1a2b3c4d'],
    ['svc-messages-2', 'Svc · Messages 2', 'session:svc-1a2b3c4d'],
  ]);
  expect(presetSignIn(signed, 'svc-1a2b3c4d', second[0].name!)).toEqual({
    ...signIn,
    name: 'Svc 2',
  });
  // Random by default, a whole UUID, and a valid account name however long the preset's.
  const long = { ...signed, signIn: 'a'.repeat(64) };
  const account = presetAccount(long, [{ ...first[0], credential: `session:${long.signIn}` }])!;
  expect(account).toMatch(/^a{31}-[0-9a-f]{32}$/);
  // A new account and its providers read apart from every account there is,
  // even one whose provider was renamed.
  const renamed = [{ ...first[0], name: 'Personal' }];
  expect(accountLabels(signed, 'svc-1a2b3c4d', { svc: signIn })).toEqual(['Svc']);
  expect(accountLabels(signed, 'svc', { svc: signIn })).toEqual([]);
  expect(
    fromPreset(signed, renamed, { account: 'svc-1a2b3c4d' }, ['Svc']).map(({ name }) => name),
  ).toEqual(['Svc 2', 'Svc · Messages 2']);
  // ChatGPT's sign-in is built in, with one account per host.
  const chatgpt: ProviderPreset = { ...signed, signIn: 'chatgpt', oauth: undefined };
  expect(presetAccount(chatgpt, first, fresh)).toBeUndefined();
  expect(presetSignIn(chatgpt, 'chatgpt', 'ChatGPT')).toBeUndefined();
});
