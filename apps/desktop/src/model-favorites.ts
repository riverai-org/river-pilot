const FAVORITES_KEY = 'river-pilot-favorite-models';

export function favoriteModels(): string[] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(FAVORITES_KEY) ?? '[]');
    return Array.isArray(stored)
      ? [...new Set(stored.filter((id): id is string => typeof id === 'string' && !!id.trim()))]
      : [];
  } catch {
    return [];
  }
}

export function toggleFavoriteModel(id: string): string[] {
  const favorites = favoriteModels();
  const next = favorites.includes(id)
    ? favorites.filter((model) => model !== id)
    : [...favorites, id];
  localStorage.setItem(FAVORITES_KEY, JSON.stringify(next));
  return next;
}

export function nextFavoriteModel(current: string, favorites: string[]): string | undefined {
  return favorites[(favorites.indexOf(current) + 1) % favorites.length];
}

const RECENT_KEY = 'river-pilot-recent-models';

/** The models the user chose in the model picker, latest first. */
export function recentModelChoices(): string[] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(RECENT_KEY) ?? '[]');
    return Array.isArray(stored)
      ? [...new Set(stored.filter((id): id is string => typeof id === 'string' && !!id.trim()))]
      : [];
  } catch {
    return [];
  }
}

/** Puts `ids` at the head of the chosen models, the first of them the latest. */
export function rememberModelChoices(...ids: string[]) {
  try {
    const next = [...new Set([...ids.filter(Boolean), ...recentModelChoices()])].slice(0, 20);
    localStorage.setItem(RECENT_KEY, JSON.stringify(next));
  } catch {
    // Storage is unavailable: the list falls back to the threads' models.
  }
}
