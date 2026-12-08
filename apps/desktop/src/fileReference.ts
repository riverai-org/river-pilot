export interface FileLocation {
  line: number;
  column: number;
}

export interface FileReference {
  path: string;
  location?: FileLocation;
}

/** Whether a path or URI reference starts with a Windows drive prefix (`C:\...`, `C:/...`, or `C:%5C...`). */
export const WINDOWS_DRIVE_PATH = /^[a-z]:(?:[\\/]|%5c)/i;

export function fileReference(href: string): FileReference | undefined {
  if (!href || href.startsWith('#')) return;
  let path = href;
  const isFileUrl = /^file:\/\//i.test(path);
  if (isFileUrl) {
    if (!URL.canParse(path)) return;
    const url = new URL(path);
    if (url.hostname && url.hostname !== 'localhost') return;
    path = url.pathname + url.hash;
  } else if (
    !WINDOWS_DRIVE_PATH.test(path) &&
    /^[a-z][a-z\d+.-]*:/i.test(path) &&
    (!/^[^/:]+:\d+(?::\d+)?$/.test(path) || /^(?:plan|brief|artifact|thread):\d{8,}$/i.test(path))
  ) {
    // A `scheme:` prefix names a URI (`doi:10.1000/182`, `arXiv:2510.13786`) unless all that
    // follows the name is a `:line` or `:line:column` location, as in `main.rs:12:3`, or a
    // Windows drive prefix (`C:\...`, `C:/...`).
    return;
  }
  const match = /(?:#L(\d+)(?:C(\d+))?(?:-L?\d+(?:C\d+)?)?|:(\d+)(?::(\d+))?)$/.exec(path);
  const location = match
    ? {
        line: Math.max(1, Number(match[1] ?? match[3])),
        column: Math.max(1, Number(match[2] ?? match[4] ?? 1)),
      }
    : undefined;
  if (match) path = path.slice(0, match.index);
  else path = path.split('#')[0];
  try {
    let decoded = decodeURIComponent(path);
    if (isFileUrl && /^\/[a-z]:[\\/]/i.test(decoded)) decoded = decoded.slice(1);
    return decoded ? { path: decoded, location } : undefined;
  } catch {
    return undefined;
  }
}

export function formatFileLocation(path: string, location?: FileLocation): string {
  if (!location) return path;
  return location.column > 1
    ? `${path}:${location.line}:${location.column}`
    : `${path}:${location.line}`;
}

/**
 * Whether inline code `text` reads as an explicit path to link without needing a workspace index:
 * no space, not an IP address or host:port (including `host:port/path`), and at least one of:
 * - an explicit path lead (`./`, `../`, `/`, `~/`),
 * - a directory separator ending in a filename with a format extension (`src/main.rs`,
 *   `日本語/設定.json`, `assets/clip.3gp2`) — an extension holds a letter (`mp3`, `7z`, `3g2`),
 *   and digits and dots ending in a digit-led part (`3.14`, `v1.2.3`, `2510.13786`,
 *   `2510.13786v2`) are identifiers or versions, not filenames, or
 * - a `:line` or `#L` location (`Makefile:12`, `main.rs:42`).
 *
 * Bare single-segment names without a directory or line (`Markdown.tsx`, `README.md`, `process.env`,
 * `v1.2.3`, `example.com`) return `false` here; real repository files are matched via
 * `bareFileCandidate` + `resolveInlineFileReference` against the workspace file index.
 */
export function inlineFileReference(text: string): boolean {
  if (/\s/.test(text) || text.length > 1024 || ipAddress(text) || hostWithPort(text)) return false;
  const reference = fileReference(text);
  return (
    !!reference &&
    (!!reference.location ||
      /^(?:\.{0,2}\/|~\/|[a-z]:[\\/]|\\\\)/i.test(reference.path) ||
      /^[^/]+(?:\/[^/]+)*\/(?![\d.]+\.\d[a-z\d]*$)[\p{L}\p{N}_.-]+\.(?=[a-z\d]*[a-z])[a-z\d]+$/iu.test(
        reference.path,
      ))
  );
}

/**
 * Whether single-token inline code `text` could be a bare repository filename without a directory
 * (e.g. `Markdown.tsx`, `README.md`, `Cargo.toml`, `Makefile`, `Dockerfile`). Ordinary lowercase
 * identifiers (`value`, `true`), dotted version numbers and identifiers (`1.2.3`, `v1.2.3`,
 * `2510.13786`, `2510.13786v2`), paths with slashes, and IP/URL strings return `false`.
 */
export function bareFileCandidate(text: string): boolean {
  if (
    !text ||
    text.length > 255 ||
    /[\s/:?#\\]/.test(text) ||
    ipAddress(text) ||
    /^v?\d+(?:\.\d+)+$/i.test(text)
  ) {
    return false;
  }
  return /^(?:[A-Z][A-Za-z0-9_-]*|(?![\d.]+\.\d[\p{L}\d]*$)[\p{L}\p{N}_.-]+\.(?=[\p{L}\d]*\p{L})[\p{L}\d]+)$/u.test(
    text,
  );
}

/**
 * Resolves an inline code token to a file link target using explicit path syntax and, for bare
 * basenames (or bare basenames with `:line`), the workspace's cached basename index.
 */
export function resolveInlineFileReference(
  text: string,
  basenames?: ReadonlyMap<string, string | null>,
): { href: string; resolved: boolean } | undefined {
  if (inlineFileReference(text)) {
    const ref = fileReference(text);
    if (ref?.location && !ref.path.includes('/') && !ref.path.includes('\\') && basenames) {
      const matched = basenames.get(ref.path);
      if (typeof matched === 'string' && matched !== ref.path) {
        return { href: formatFileLocation(matched, ref.location), resolved: true };
      }
    }
    return { href: text, resolved: false };
  }
  if (basenames && bareFileCandidate(text)) {
    const matched = basenames.get(text);
    if (typeof matched === 'string') {
      return { href: matched, resolved: true };
    }
  }
  return undefined;
}

/**
 * Whether `text` is an IP address: IPv4 as four decimal octets of at most 255 (`34.182.168.14`),
 * or IPv6 as the URL standard parses it (`::1`, `2001:db8::1`, `::ffff:10.0.0.1`), bare or in
 * brackets; alone, as a CIDR block (`10.0.0.0/8`, `2001:db8::/32`), or with a port
 * (`10.0.0.1:8080`, `[::1]:443`). A bare IPv6 address takes no port, which would read as its last
 * group.
 */
function ipAddress(text: string): boolean {
  const v4 = /^(\d{1,3}(?:\.\d{1,3}){3})(?:\/\d{1,2}|:\d+)?$/.exec(text);
  if (v4) return v4[1].split('.').every((octet) => Number(octet) <= 255);
  const v6 = /^(?:\[([\da-f:.]+)\](?:\/\d{1,3}|:\d+)?|([\da-f:.]+)(?:\/\d{1,3})?)$/i.exec(text);
  const address = v6?.[1] ?? v6?.[2];
  return !!address && address.includes(':') && URL.canParse(`http://[${address}]/`);
}

/*
 * A host with a port and a file at a line share one shape, `name.suffix:digits`, and many
 * top-level domains are also file extensions (`.rs`, `.py`, `.md`, `.sh`, `.ts`, `.go`, `.pl`,
 * `.ai`, `.io`, `.org`), so only the suffix tells `api.example.com:443` from
 * `config.prod.yaml:3`. Reading a name as a host is a cautious guess from these two short lists,
 * and they stay short: a host they miss links, as before, which costs a failed lookup when
 * clicked, while a file they took would lose its link. So a suffix that files share reads as a
 * host's only with a number of 100 or more, likelier a port than a line, which leaves one
 * accepted loss: a lowercase file with such a suffix cited at a later line, as `jail.local:120`,
 * reads as a host, and takes a `./` lead to link. The extensions above, and `.org` (Org mode),
 * `.app` (an app bundle), `.example` (`config.example`) and `.test` (lit tests), are left off
 * both lists on purpose.
 */

/**
 * Suffixes that only hosts' names end in, so that any name ending in one names a host:
 *
 * - `internal`: the top-level domain ICANN reserves for private networks, and cloud internal DNS.
 * - `lan`, `localdomain`: common private network names.
 * - `localhost`: loopback names (RFC 6761), such as `app.localhost`.
 * - `arpa`: `home.arpa` (RFC 8375) and the reverse lookup zones.
 * - `cloud`: a public top-level domain.
 * - `cluster.local`, `ts.net`: Kubernetes' cluster names and Tailscale's machine names, whose
 *   last labels files share too (`SHARED_HOST_SUFFIXES`).
 */
const HOST_SUFFIXES = new Set([
  'internal',
  'lan',
  'localdomain',
  'localhost',
  'arpa',
  'cloud',
  'cluster.local',
  'ts.net',
]);

/**
 * Suffixes that hosts' names end in and some files' do too, so that a name ending in one names a
 * host only when its number is a port of 100 or more; a smaller one reads as a line, as in
 * `jail.local:12`:
 *
 * - `local`: multicast DNS (RFC 6762), as in `printer.local:631`; also a local variant of a
 *   file, as in `jail.local` or `rc.local`.
 * - `svc`: Kubernetes service names, as in `redis.default.svc:6379`; also a WCF service file.
 * - `com`, `net`, `dev`: public top-level domains; also a Gaussian input or DOS program, a KiCad
 *   netlist, and a development variant of a file, as in `webpack.config.dev`.
 */
const SHARED_HOST_SUFFIXES = new Set(['local', 'svc', 'com', 'net', 'dev', 'ai', 'io', 'org']);

/**
 * Whether `text` is a named host with a port (optionally followed by a URL path, e.g.
 * `localhost:3000/index.html` or `api.example.com:443/v1`), as in
 * `viewer.acme-amd-api.mad.internal:8000`, `api.example.com:443` or `printer.local:631`: a DNS
 * name of two or more labels, a colon, and a port from 1 to 65535 without a leading zero. Each
 * label holds lowercase letters, digits and hyphens, neither first nor last a hyphen, at most 63
 * of them, and the name at most 253; a capital reads as a file's name, as in `Makefile.local:12`
 * or `Dockerfile.dev:345`. The name ends in one of `HOST_SUFFIXES`, or in one of
 * `SHARED_HOST_SUFFIXES` with a port of 100 or more. `localhost` alone takes any port too, since
 * RFC 6761 reserves it for loopback, as in `localhost:3000`; any other single word with a port,
 * such as `Makefile:12` or `local:12`, is a file at a line. A lead, such as `./printer.local:631`,
 * makes any of these a path.
 */
function hostWithPort(text: string): boolean {
  const slash = text.indexOf('/');
  const authority = slash >= 0 ? text.slice(0, slash) : text;
  const match = /^([a-z\d.-]{1,253}):([1-9]\d{0,4})$/.exec(authority);
  const port = Number(match?.[2]);
  if (!match || port > 65535) return false;
  const labels = match[1].split('.');
  if (!labels.every((label) => /^[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?$/.test(label))) return false;
  if (labels.length === 1) return labels[0] === 'localhost';
  const suffix = labels.at(-1)!;
  return (
    HOST_SUFFIXES.has(suffix) ||
    HOST_SUFFIXES.has(labels.slice(-2).join('.')) ||
    (SHARED_HOST_SUFFIXES.has(suffix) && port >= 100)
  );
}
