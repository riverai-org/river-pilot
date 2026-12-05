/**
 * Sortie's titles are Matisse EB where the machine has it, and Times New
 * Roman Bold where it does not. The two are squeezed by different shares, so
 * the root says which one drew: `data-sortie-face='matisse'` once the face
 * `sortie.css` names has loaded from the machine's own fonts.
 */
const FACE = 'Sortie Matisse';
let asked = false;

export function markSortieFace() {
  if (asked) return;
  asked = true;
  const root = document.documentElement;
  // A document that cannot say what it has loaded, as a test's cannot, draws Times.
  const fonts = document.fonts as FontFaceSet | undefined;
  if (!fonts) return;
  let tries = 0;
  const ask = () => {
    // The theme may be worn before its stylesheet has arrived, and a face nothing has named yet
    // loads as nothing: wait for the name, for a while.
    const named = [...fonts].some((face) => face.family.replace(/['"]/g, '') === FACE);
    if (!named) {
      if (++tries < 40) window.setTimeout(ask, 250);
      return;
    }
    // A face that is not installed loads nothing, or refuses: either way, Times.
    void fonts
      .load(`700 16px '${FACE}'`)
      .then((faces) => {
        if (faces.length > 0) root.dataset.sortieFace = 'matisse';
      })
      .catch(() => undefined);
  };
  ask();
}
