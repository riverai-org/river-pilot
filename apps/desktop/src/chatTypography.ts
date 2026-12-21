import { createContext, createElement, type ReactNode } from 'react';

export type ChatDirectionMode = 'ltr' | 'auto' | 'rtl';

/** HTML `dir` value for chat prose and inputs; omitted in default LTR for zero DOM churn. */
export function chatDir(direction: ChatDirectionMode): 'auto' | 'rtl' | undefined {
  return direction === 'ltr' ? undefined : direction;
}

const STRONG_RTL =
  /[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF\u{10800}-\u{10FFF}\u{1E800}-\u{1EFFF}]/u;
const LETTER = /\p{L}/u;

/** First strong directional character in `text`, following UBA P2/P3 (undefined if none). */
export function firstStrongDirection(text: string): 'ltr' | 'rtl' | undefined {
  for (const ch of text) {
    if (ch === '\u200F' || ch === '\u061C') return 'rtl';
    if (ch === '\u200E') return 'ltr';
    if (!LETTER.test(ch)) continue;
    return STRONG_RTL.test(ch) ? 'rtl' : 'ltr';
  }
  return undefined;
}

/** Refresh font-dependent chat layout even when its outer dimensions stay fixed. */
export const ChatFontSize = createContext(14);

/** Base direction of chat prose, never application chrome or technical runs. */
export const ChatTextDirection = createContext<ChatDirectionMode>('ltr');

/** Chat typography and text direction follow a config echo together. */
export function ChatTypography({
  fontSize,
  direction,
  children,
}: {
  fontSize: number;
  direction: ChatDirectionMode;
  children: ReactNode;
}) {
  return createElement(
    ChatTextDirection,
    { value: direction },
    createElement(ChatFontSize, { value: fontSize }, children),
  );
}
