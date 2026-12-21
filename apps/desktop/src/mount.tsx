import React from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { installContextMenuGuard } from './contextMenuGuard';
import { keepEscapeInApp } from './hooks';
import { trackInputModality } from './inputModality';
import { reconcileStaleTaggedBrowserTabs } from './linkActions';
import { startPerfProbe } from './perfProbe';
import { listenForReload } from './reload';
import { RenderFailure, reportCarriedFailure } from './RenderFailure';
import { trackWindowVisibility } from './threadSpinner';
import { refreshUserThemes } from './userThemes';
import './style.css';
import './turn.css';
import './states.css';
import './history.css';
import './controls.css';
import './settings.css';
import './composer.css';
import './answer.css';
import './destinations.css';
import './firstrun.css';
import './commandPalette.css';
import './threadMenu.css';
import './thread-notice.css';
import './inbox.css';
import './overview.css';
import './widths.css';
import './exit.css';
import './changes.css';
import './new-thread-bar.css';
import './task-lists.css';
import './dock.css';
import './decisionDock.css';
import './sidebar-focus.css';
import './themes.css';
import './share.css';
import './sortie.css';
import './userthemes.css';

export function mount() {
  keepEscapeInApp();
  trackWindowVisibility();
  startPerfProbe();
  trackInputModality();
  // The window opened in the theme it kept; the folder says whether that file is still there.
  void refreshUserThemes();
  installContextMenuGuard();
  reconcileStaleTaggedBrowserTabs();
  void listenForReload();
  reportCarriedFailure(sessionStorage);
  createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      <RenderFailure part="window" window>
        <App />
      </RenderFailure>
    </React.StrictMode>,
  );
}
