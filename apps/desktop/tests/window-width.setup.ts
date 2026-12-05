// jsdom's window is 1,024 px wide, where the workspace pane is a sheet. Tests
// run in the app's default window width, three columns, unless they set one.
if (typeof window !== 'undefined')
  Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1440 });
