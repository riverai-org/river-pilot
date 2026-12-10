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
  {
    page: 'connections',
    label: 'Connections',
    groups: ['Hosts', 'Phones'],
  },
  {
    page: 'privacy',
    label: 'Privacy',
    groups: [
      'Shared with providers',
      'Updates',
      'Where your data goes',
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

/** A page of Settings, or one group on it. */
export interface SettingTarget {
  page: (typeof SETTINGS_INDEX)[number]['page'];
  group?: string;
}
