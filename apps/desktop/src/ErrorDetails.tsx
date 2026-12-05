import { isLinkError } from './linkError';

/** A message with its error text folded under Details; a link error's text is never shown. */
export function ErrorDetails({ message, detail }: { message: string; detail: string }) {
  return (
    <div className="error-details">
      <p role="alert">{message}</p>
      {!isLinkError(detail) && (
        <details>
          <summary>Details</summary>
          <pre>{detail}</pre>
        </details>
      )}
    </div>
  );
}
