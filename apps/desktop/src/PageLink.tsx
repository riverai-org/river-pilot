import { openWebUrl, safeWebUrl } from './openLink';

/** A link that opens `url` in the browser, showing its address or `label`. */
export function PageLink({ url, label }: { url: string; label?: string }) {
  const safe = safeWebUrl(url);
  const text = label ?? url.replace(/^https:\/\//, '');
  if (!safe) return <span>{text}</span>;
  return (
    <a
      href={safe}
      rel="noopener noreferrer"
      title={safe}
      onClick={(event) => {
        event.preventDefault();
        void openWebUrl(safe).catch(() => {});
      }}
    >
      {text}
    </a>
  );
}
