/** The drag carries files from outside the page, such as from Finder. */
export function hasFiles(event: { dataTransfer: DataTransfer | null }) {
  return Array.from(event.dataTransfer?.types ?? []).includes('Files');
}

/**
 * Dropping the drag here would navigate the window: a file anywhere, or a
 * link outside a text field. Text fields accept dropped links as text.
 */
function navigates(event: DragEvent) {
  if (hasFiles(event)) return true;
  if (!Array.from(event.dataTransfer?.types ?? []).includes('text/uri-list')) return false;
  return !(
    event.target instanceof Element &&
    event.target.closest('input, textarea, [contenteditable]:not([contenteditable="false"])')
  );
}

/**
 * The webview hands drops to the page (`dragDropEnabled: false`), so a file
 * or link dropped outside every drop target would navigate the window to it
 * and replace the app. Refuse those drops instead. Drop targets call
 * `preventDefault` on `dragover` first, which this guard leaves alone.
 */
export function guardFileDrops(target: Window = window) {
  const over = (event: DragEvent) => {
    if (event.defaultPrevented || !navigates(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'none';
  };
  const drop = (event: DragEvent) => {
    if (navigates(event)) event.preventDefault();
  };
  target.addEventListener('dragover', over);
  target.addEventListener('drop', drop);
  return () => {
    target.removeEventListener('dragover', over);
    target.removeEventListener('drop', drop);
  };
}
