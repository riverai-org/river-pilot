import { tagHighlighter, tags } from '@lezer/highlight';

export const syntaxHighlighter = tagHighlighter([
  { tag: [tags.keyword, tags.meta], class: 'tok-keyword' },
  { tag: [tags.string, tags.regexp, tags.escape, tags.inserted], class: 'tok-string' },
  { tag: [tags.number, tags.bool, tags.atom, tags.literal], class: 'tok-number' },
  {
    tag: [tags.propertyName, tags.attributeName, tags.constant(tags.name)],
    class: 'tok-propertyName',
  },
  { tag: tags.tagName, class: 'tok-tagName' },
  {
    tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.macroName],
    class: 'tok-function',
  },
  { tag: [tags.heading, tags.link, tags.url], class: 'tok-link' },
  { tag: tags.comment, class: 'tok-comment' },
  { tag: [tags.invalid, tags.deleted], class: 'tok-invalid' },
  { tag: tags.strong, class: 'tok-strong' },
  { tag: tags.emphasis, class: 'tok-emphasis' },
  { tag: tags.strikethrough, class: 'tok-strikethrough' },
]);
