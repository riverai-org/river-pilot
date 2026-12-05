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
