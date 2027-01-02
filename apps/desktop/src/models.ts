import type { ModelGroup, ModelList, ModelOption, Thread } from './types';

export function threadContextWindow(
  thread: Pick<Thread, 'contextWindow' | 'window'>,
): number | null {
  return thread.contextWindow ?? (thread.window || null);
}

/** What a model takes when its provider's listing has not said. */
const DEFAULT_EFFORTS: readonly string[] = ['low', 'medium', 'high', 'xhigh'];

/**
 * The efforts each listed model takes, from each host's latest catalog, by
 * `effortKey`: two hosts may configure one provider id apart.
 */
const listedEfforts = new Map<string, { request: number; levels: readonly string[] }>();
let nextListing = 0;

/** A model's key among the efforts: this computer's by its reference, a linked host's apart. */
function effortKey(model: string, host: string | undefined): string {
  return host ? `${host}\n${model}` : model;
}

/** Concurrent catalogs can overlap. Only a newer listing of the same model
 * on the same host supersedes its efforts. */
export function beginEffortListing(host?: string) {
  const request = ++nextListing;
  return (models: readonly ModelOption[]) => {
    for (const model of models) {
      if (!model.efforts) continue;
      const key = effortKey(model.id, host);
      if ((listedEfforts.get(key)?.request ?? 0) < request)
        listedEfforts.set(key, { request, levels: model.efforts });
    }
  };
}

export function rememberEfforts(models: readonly ModelOption[], host?: string) {
  beginEffortListing(host)(models);
}

/**
 * Whether a catalog of this computer, or of the linked host `host` names, has
 * reported the efforts `model` takes.
 */
export function hasListedEfforts(model: string, host?: string): boolean {
  return listedEfforts.has(effortKey(model, host));
}

/**
 * The reasoning efforts `model` takes on this computer, or on the linked
 * host `host` names, as its provider's listing there gives them (the
 * provider's dialect in crates/core/src/provider.rs); empty when it takes
 * none. A model no catalog of that host has listed offers the common four.
 */
export function modelEfforts(model: string, host?: string): readonly string[] {
  return listedEfforts.get(effortKey(model, host))?.levels ?? DEFAULT_EFFORTS;
}

/**
 * `effort` when `model` takes it, on this computer or the linked host
 * `host` names, else `high` or the highest it takes.
 */
export function modelEffort(model: string, effort: string, host?: string): string {
  const efforts = modelEfforts(model, host);
  if (efforts.length === 0 || efforts.includes(effort)) return effort;
  return efforts.includes('high') ? 'high' : efforts[efforts.length - 1];
}

/** A context window's size in a few characters: `400K`, `1M`. */
export function windowLabel(tokens: number): string {
  return tokens >= 1_000_000 ? `${tokens / 1_000_000}M` : `${Math.round(tokens / 1000)}K`;
}

export function effortLabel(level: string): string {
  return level === 'xhigh' ? 'Extra High' : level;
}

function score(query: string, text: string): number {
  if (!query) return 1;
  const haystack = text.toLowerCase();
  const needle = query.toLowerCase();
  if (haystack === needle) return 4;
  if (haystack.startsWith(needle)) return 3;
  if (haystack.includes(needle)) return 2;
  let index = 0;
  for (const char of needle) {
    index = haystack.indexOf(char, index);
    if (index < 0) return 0;
    index += 1;
  }
  return 1;
}

// Newest first within a family: `gpt-5.6` before `gpt-5.5`, `claude-opus-5-5`
// before `claude-opus-5`, and a bare id before its variants (`gpt-5.5` before
// `gpt-5.5-mini`). Families (the text before the version) sort alphabetically.
export function newestFirst(a: string, b: string): number {
  const parse = (id: string) => {
    const match = id.match(/^(\D*)(\d+(?:[.-]\d+)*)(.*)$/);
    if (!match) return { family: id, version: [] as number[], variant: '' };
    return { family: match[1], version: match[2].split(/[.-]/).map(Number), variant: match[3] };
  };
  const left = parse(a);
  const right = parse(b);
  if (left.family !== right.family) return left.family.localeCompare(right.family);
  for (let index = 0; index < Math.max(left.version.length, right.version.length); index++) {
    const difference = (right.version[index] ?? 0) - (left.version[index] ?? 0);
    if (difference !== 0) return difference;
  }
  if (!left.variant !== !right.variant) return left.variant ? 1 : -1;
  return left.variant.localeCompare(right.variant);
}

/** Compare only siblings from the same provider, keeping size and capability variants separate. */
export function olderModels(models: ModelOption[]) {
  const older = new Set<string>();
  const latest = new Map<string, { id: string; name: string; date: string }>();
  for (const model of models) {
    const raw = model.model ?? model.id;
    const date = raw.match(/-(20\d\d-?\d\d-?\d\d)$/)?.[1] ?? '';
    const name = date ? raw.slice(0, -date.length - 1) : raw;
    // A parameter count (`8B`, `70b`, `1.5m`) is a size of the model, not a version of it:
    // it stays in the family, so a smaller model is never folded under a larger one.
    const sizes: string[] = [];
    const sized = name.replace(/(^|[-_ ])(\d+(?:\.\d+)?[bm])(?=$|[-_ :])/gi, (_, lead, size) => {
      sizes.push(String(size).toLowerCase());
      return `${lead}#`;
    });
    const parts = sized.match(/^(\D+?)(\d+(?:[.-]\d+)*)(.*)$/);
    const family = `${parts ? `${parts[1]}#${parts[3]}` : sized}#${sizes.join(',')}`;
    const key = `${providerOf(model)}\n${family}`;
    const previous = latest.get(key);
    const candidate = { id: model.id, name, date: date.replaceAll('-', '') };
    if (previous) {
      const order = newestFirst(name, previous.name);
      if (
        order > 0 ||
        (order === 0 && (!previous.date || (date && previous.date >= candidate.date)))
      ) {
        older.add(model.id);
        continue;
      }
      older.add(previous.id);
    }
    latest.set(key, candidate);
  }
  return older;
}

export type ModelRow = {
  model: Partial<ModelOption> & { id: string };
  /** The heading the row lists under; empty for none. */
  group: string;
  /**
   * Which list the row belongs to: `favorites`, `recent`, `provider:<id>`
   * with the id of the provider that leads its group, or empty for none. A
   * heading starts where this changes, so two groups never share one even
   * if their headings read alike.
   */
  section: string;
  /**
   * The row shows the id its provider serves alone: its group's heading,
   * or the `source` beside it, names the provider, and no other model of
   * the group serves the same id.
   */
  bare?: boolean;
  /**
   * Beside a listed model that is not under its group's heading (a
   * favorite, a recent one, a search result), that group's heading.
   */
  source?: string;
};

/** The headings Favorites and recents list under, which no group's may read as. */
const OWN_HEADINGS = ['Favorites', 'recent'];

/** The provider part of a `<provider>/<model>` reference, if any. */
function providerOf(model: ModelRow['model']): string {
  return model.provider ?? (model.id.includes('/') ? model.id.slice(0, model.id.indexOf('/')) : '');
}

/**
 * The group a model lists under, as the id of the provider that leads it:
 * the providers one sign-in adds (one per wire API) list as one. An older
 * host names no group, and each provider is its own.
 */
function groupOf(model: ModelRow['model']): string {
  return model.group || providerOf(model);
}

/**
 * Each group's heading: its name, and its id beside it when another
 * heading reads the same, so two groups of one kind (`OpenAI` and a second
 * `OpenAI` key, or two accounts of one sign-in) never read alike. An id has
 * no spaces or parentheses, so two groups with their ids never read alike,
 * and a name that reads as another's name with its id gets its own id in
 * turn. A group with no name reads as its id, beside its id only if that
 * too collides.
 */
function groupHeadings(models: readonly ModelOption[]): Map<string, string> {
  const names = new Map<string, string>();
  for (const model of models) {
    const id = groupOf(model);
    if (!names.has(id)) names.set(id, (model.group ? model.groupName : model.providerName) || id);
  }
  const apart = (id: string) => `${names.get(id)} (${id})`;
  const headings = new Map(names);
  for (;;) {
    const counts = new Map<string, number>(OWN_HEADINGS.map((heading) => [heading, 1]));
    for (const heading of headings.values()) counts.set(heading, (counts.get(heading) ?? 0) + 1);
    const colliding = [...headings].filter(
      ([id, heading]) => (counts.get(heading) ?? 0) > 1 && heading !== apart(id),
    );
    if (!colliding.length) return headings;
    for (const [id] of colliding) headings.set(id, apart(id));
  }
}

/** What a model list entry's provider is called: its group's name, else its own. */
export function groupName(entry: ModelGroup & { providerName?: string }, id: string): string {
  return (entry.group ? entry.groupName : entry.providerName) || entry.group || id;
}

/**
 * How the model reference `id` reads on its own, as in the composer's model
 * chip: the id its provider serves and its group's heading in the picker
 * (`glm53 · Hosted`, `m · Hosted (hosted-2)` beside another `Hosted`), from
 * a loaded model list; the reference as it is while none is loaded, or when
 * another model of its group would read the same.
 */
/**
 * Model `id` as the model menu's side shows it: the name its provider
 * serves, split into who made it (its prefix, if it has one) and the rest,
 * and the provider's group heading; the id itself where the list cannot say.
 */
export function modelParts(
  list: ModelList | undefined,
  id: string,
): { name: string; maker?: string; provider?: string } {
  const model = list?.models.find((entry) => entry.id === id);
  const served = model?.model ?? id;
  const slash = served.lastIndexOf('/');
  const split =
    slash > 0 ? { maker: served.slice(0, slash), name: served.slice(slash + 1) } : { name: served };
  return model
    ? { ...split, provider: groupHeadings(list!.models).get(groupOf(model)) ?? groupOf(model) }
    : split;
}

/** Format known versioned catalog names, leaving custom references intact. */
export function modelName(id: string): string {
  const name = id.replace(/^(?:deepseek-ai|zai-org|moonshotai|meta-llama|Qwen)\//i, '');
  const match = name.match(
    /^(claude|gpt|gemini|glm|deepseek|kimi|llama|qwen|grok|mistral|muse)[- ]?((?:[a-z]+-)*[a-z]?\d[\w.:-]*)$/i,
  );
  if (!match) return id;
  const family = match[1].toLowerCase();
  const brand =
    ({ gpt: 'GPT', glm: 'GLM', deepseek: 'DeepSeek' } as Record<string, string>)[family] ??
    family[0].toUpperCase() + family.slice(1);
  // A version that repeats its family's initial (`Kimi-K3.1`) reads without it.
  const initial = new RegExp(`^${family[0]}(?=\\d)`, 'i');
  const parts = match[2]
    .replace(initial, '')
    .replace(/(\d)-(\d)(?=-|$)/, '$1.$2')
    .split('-');
  const version = parts.map((part) => part.charAt(0).toUpperCase() + part.slice(1)).join(' ');
  return brand + (family === 'gpt' ? '-' : ' ') + version;
}

export function modelLabel(list: ModelList | undefined, id: string): string {
  const model = list?.models.find((entry) => entry.id === id);
  if (!model?.model) return id;
  const group = groupOf(model);
  const alike = list!.models.some(
    (other) =>
      other !== model &&
      groupOf(other) === group &&
      (other.model === model.model || other.id === model.model),
  );
  if (alike) return id;
  return `${model.model} · ${groupHeadings(list!.models).get(group) ?? group}`;
}

/**
 * The first of each group's entries, in order: the providers one sign-in
 * adds fail or sign out alike, and say so once, under the group's name.
 * `id` names an entry's provider, the group of an older host's entry.
 */
export function onePerGroup<T extends ModelGroup>(entries: readonly T[], id: (entry: T) => string) {
  const seen = new Set<string>();
  return entries.filter((entry) => {
    const group = entry.group || id(entry);
    if (seen.has(group)) return false;
    seen.add(group);
    return true;
  });
}

// Search lists favorites, then the rest, each by score; otherwise favorites,
// recents, then each group's models in the configured order of the providers
// that lead them (`providers`).
export function rankModels(
  models: ModelOption[],
  query: string,
  recent: string[],
  favorites: string[] = [],
  providers: string[] = [],
): ModelRow[] {
  const catalog = new Map(models.map((model) => [model.id, model]));
  const headings = groupHeadings(models);
  const heading = (model: ModelRow['model']) => headings.get(groupOf(model)) ?? groupOf(model);
  const rank = (model: ModelRow['model']) => {
    const index = providers.indexOf(groupOf(model));
    return index < 0 ? providers.length : index;
  };
  const recency = (id: string) => {
    const index = recent.indexOf(id);
    return index < 0 ? recent.length : index;
  };
  const byOwner = (a: ModelRow['model'], b: ModelRow['model']) =>
    rank(a) - rank(b) ||
    groupOf(a).localeCompare(groupOf(b)) ||
    newestFirst(a.model ?? a.id, b.model ?? b.id) ||
    providerOf(a).localeCompare(providerOf(b));
  // A listed model shows the id its provider serves, unless that would read
  // as another model of its group: another of the group's providers serves
  // the same id, or it reads as another's reference (`hosted/shared` served
  // by `hosted-chat`). References never read alike, so neither do the labels.
  const inGroup = (model: ModelRow['model'], label: string) => `${groupOf(model)}\n${label}`;
  const served = new Map<string, number>();
  for (const model of models) {
    const key = inGroup(model, model.model ?? model.id);
    served.set(key, (served.get(key) ?? 0) + 1);
  }
  const references = new Set(models.map((model) => inGroup(model, model.id)));
  const bare = (model: ModelRow['model']) =>
    !!model.model &&
    served.get(inGroup(model, model.model)) === 1 &&
    !references.has(inGroup(model, model.model));
  // A row away from its group's heading names the group beside it.
  const away = (model: ModelRow['model'], group: string, section: string): ModelRow => ({
    model,
    group,
    section,
    bare: bare(model),
    source: catalog.has(model.id) ? heading(model) : undefined,
  });
  const starred = favorites.map((id) => away(catalog.get(id) ?? { id }, 'Favorites', 'favorites'));
  if (query) {
    return (
      [
        ...starred.map((row) => row.model),
        ...models.filter((model) => !favorites.includes(model.id)),
      ]
        // A model's own id counts as much as its reference: `gpt-5.5` is an
        // exact match for `openai/gpt-5.5`.
        .map((model) => ({
          model,
          score: Math.max(
            score(query, model.id),
            model.model ? score(query, model.model) : 0,
            score(query, modelName(model.model ?? model.id)),
          ),
        }))
        .filter((entry) => entry.score > 0)
        .sort(
          (a, b) =>
            Number(favorites.includes(b.model.id)) - Number(favorites.includes(a.model.id)) ||
            b.score - a.score ||
            recency(a.model.id) - recency(b.model.id) ||
            byOwner(a.model, b.model),
        )
        .map(({ model }) => away(model, '', ''))
    );
  }
  const remaining = models.filter((model) => !favorites.includes(model.id));
  const recents = remaining
    .filter((model) => recent.includes(model.id))
    .sort((a, b) => recency(a.id) - recency(b.id))
    .map((model) => away(model, 'recent', 'recent'));
  const rest = remaining
    .filter((model) => !recent.includes(model.id))
    .sort(byOwner)
    .map((model) => ({
      model,
      group: heading(model),
      section: `provider:${groupOf(model)}`,
      bare: bare(model),
    }));
  return [...starred, ...recents, ...rest];
}
