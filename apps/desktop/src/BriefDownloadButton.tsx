import { useRef, useState } from 'react';
import { ActionMenu, belowEnd, type MenuAction, type MenuPlace } from './ActionMenu';
import { SaveIcon } from './contentActions';

/** Opens the ways to download a brief (`briefDownloads`), each confirming at the button. */
export function BriefDownloadButton({
  downloads,
  label = 'Download',
  className,
}: {
  downloads(anchor: HTMLElement | null): MenuAction[];
  label?: string;
  className: string;
}) {
  const button = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<MenuPlace & { actions: MenuAction[] }>();
  return (
    // Through React, a click in the menu would reach the list row the button sits in.
    <span className="brief-download" onClick={(event) => event.stopPropagation()}>
      <button
        ref={button}
        type="button"
        className={className}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={menu !== undefined}
        title="Download"
        onClick={({ currentTarget }) =>
          setMenu(
            menu ? undefined : { ...belowEnd(currentTarget), actions: downloads(currentTarget) },
          )
        }
      >
        <SaveIcon />
      </button>
      {menu && (
        <ActionMenu
          at={menu}
          label="Download"
          actions={menu.actions}
          close={() => setMenu(undefined)}
          toggle={button}
        />
      )}
    </span>
  );
}
