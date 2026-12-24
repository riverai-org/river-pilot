/**
 * Where each setting lives: Settings' pages and the groups on them, by the
 * names Settings shows. The command palette lists these and opens Settings on
 * one. `tests/settings-index.test.tsx` holds this to what Settings renders.
 */
export const SETTINGS_INDEX = [
  {
    page: 'general',
    label: 'General',
    groups: ['Workspace', 'Worktrees', 'Notifications', 'Search', 'Browser', 'Power', 'Daily'],
  },
  {
    page: 'appearance',
    label: 'Appearance',
    groups: ['Theme', 'Your own themes', 'Mode', 'Layout', 'Text', 'Editor'],
    also: 'sidebar fold idle collapse needs you tab',
  },
  {
    page: 'agent',
    label: 'Agent',
    groups: [
      'Model',
      'Permissions',
      'Messages',
      'Web search',
      'Serper',
      'Memory',
      'Sidebar',
      'Briefs',
      'HTML previews',
    ],
  },
  // Each provider set up is a group in the Providers list, named after it.
  { page: 'endpoints', label: 'Providers', groups: ['Providers'] },
  { page: 'hosts', label: 'Hosts', groups: [], also: 'connections GitHub CLI gh' },
  { page: 'phones', label: 'Phones', groups: [], also: 'connections' },
  {
    page: 'sharing',
    label: 'Sharing',
    groups: ['Active Shares', 'Custom Share Destinations'],
    also: 'custom share destination http byo',
  },
  {
    page: 'privacy',
    label: 'Privacy',
    groups: [
      'Shared with providers',
      'Updates',
      'Where your data goes',
      'Usage analytics',
      'Data on this machine',
      'Delete',
    ],
  },
  { page: 'keys', label: 'Keyboard', groups: [] },
  {
    page: 'about',
    label: 'About',
    groups: ['River Pilot', 'Memory usage', 'Third-party licenses'],
  },
] as const;

export type SettingsPageId = (typeof SETTINGS_INDEX)[number]['page'];
/** Legacy page ids kept for backwards-compatible deep links into Settings. */
export type LegacySettingsPageId = 'connections';

/** A page of Settings, or one group on it. */
export interface SettingTarget {
  page: SettingsPageId | LegacySettingsPageId;
  group?: string;
  /** Open the sign-in group for this provider after a billing refusal. */
  providerId?: string;
  /** Open the Add provider sheet as Settings opens on Providers. */
  addProvider?: boolean;
}
