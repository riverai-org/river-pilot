import { useContext, useLayoutEffect, useRef } from 'react';
import { AddProvider } from './AddProvider';
import type { ChatgptAccount } from './ChatgptControls';
import { DaemonCapabilities } from './hooks';
import { useModelCatalog } from './model-catalog';
import { useAddable, type ProviderCatalog } from './ProviderSettings';
import type { Config, ProviderPreset } from './types';

/**
 * "Add provider" straight from the setup wizard, with no Settings under it: the same sheet,
 * fed from the configuration as it stands, and saving through `setUp`, as the wizard's own
 * sign-in does. Whatever it adds, the wizard's connection check sees in the configuration.
 */
export function SetupAddProvider({
  config,
  presets,
  chatgpt,
  setUp,
  close,
  fail,
}: {
  config: Config;
  /** The presets the host offers; the sheet lists those that can be added here. */
  presets: ProviderPreset[];
  chatgpt: ChatgptAccount;
  /** Applies a configuration patch. */
  setUp(patch: Record<string, unknown>): Promise<void>;
  close(): void;
  fail(error: unknown): void;
}) {
  const { addable } = useAddable(presets);
  const catalog: ProviderCatalog = useModelCatalog(config);
  const capabilities = useContext(DaemonCapabilities);
  // The list as it stands now, for work the sheet finishes after the render that started it.
  const latest = useRef(config.providers);
  useLayoutEffect(() => {
    latest.current = config.providers;
  });
  const save = async (patch: Record<string, unknown>) => {
    try {
      await setUp(patch);
      return true;
    } catch (error) {
      fail(error);
      return false;
    }
  };
  if (!addable) return null;
  return (
    <AddProvider
      presets={addable}
      providers={config.providers}
      signIns={config.signIns ?? {}}
      chatgpt={chatgpt}
      canCheck={capabilities.includes('check_provider')}
      models={catalog.list}
      loading={catalog.loading}
      add={(added, signIn) =>
        save({
          ...(signIn ? { signIns: { [signIn.account]: signIn.config } } : {}),
          providers: [...latest.current, ...added],
        })
      }
      remove={(ids) =>
        save({ providers: latest.current.filter((provider) => !ids.includes(provider.id)) })
      }
      // There is no provider list to show it in here: the wizard goes on from what was added.
      show={close}
      close={close}
      fail={fail}
    />
  );
}
