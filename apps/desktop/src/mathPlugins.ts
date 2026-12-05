import remarkMath from 'remark-math';
import type { Code, Construct, Extension, State, TokenizeContext } from 'micromark-util-types';
import type { Plugin } from 'unified';
import type { Root } from 'mdast';
import { visit } from 'unist-util-visit';
import { factorySpace } from 'micromark-factory-space';

// remark-math's token names, handled by its existing mdast converters.
declare module 'micromark-util-types' {
  interface TokenTypeMap {
    mathText: 'mathText';
    mathTextSequence: 'mathTextSequence';
    mathTextData: 'mathTextData';
    mathFlow: 'mathFlow';
    mathFlowFence: 'mathFlowFence';
    mathFlowValue: 'mathFlowValue';
  }
}

const DOLLAR = 36;
const BACKSLASH = 92;
const SPACE = 32;
const TAB = -2;
const VIRTUAL_SPACE = -1;

const lineEnding = (code: Code) => code !== null && code < TAB;
const whitespace = (code: Code) =>
  code === SPACE || code === TAB || code === VIRTUAL_SPACE || lineEnding(code);
const digit = (code: Code) => code !== null && code >= 48 && code <= 57;

/**
 * `$…$` inline math under Pandoc's rule: the opening `$` is not followed by
 * whitespace, the closing `$` does not follow whitespace and is not followed
 * by a digit, and `\$` inside is literal. A `$` that fails the rule is plain
 * text and opens nothing, so prices and shell variables (`$5 and $10`,
 * `$HOME or $PATH`) keep their Markdown, and a later `$x$` still renders.
 * Emits remark-math's tokens, so its mdast handlers build `inlineMath`.
 */
const pandocMathText: Construct = {
  name: 'pandocMathText',
  previous(this: TokenizeContext, code: Code) {
    return code !== DOLLAR || this.events.at(-1)?.[1].type === 'characterEscape';
  },
  tokenize(effects, ok, nok) {
    let afterWhitespace = false;
    const start: State = (code) => {
      effects.enter('mathText');
      effects.enter('mathTextSequence');
      effects.consume(code);
      effects.exit('mathTextSequence');
      return afterOpen;
    };
    const afterOpen: State = (code) => {
      if (code === null || code === DOLLAR || whitespace(code)) return nok(code);
      effects.enter('mathTextData');
      return data(code);
    };
    const data: State = (code) => {
      if (code === null) return nok(code);
      if (lineEnding(code)) {
        effects.exit('mathTextData');
        return newline(code);
      }
      if (code === DOLLAR) {
        if (afterWhitespace) return nok(code);
        effects.exit('mathTextData');
        effects.enter('mathTextSequence');
        effects.consume(code);
        return afterClose;
      }
      afterWhitespace = whitespace(code);
      effects.consume(code);
      return code === BACKSLASH ? escaped : data;
    };
    const escaped: State = (code) => {
      if (code === null || lineEnding(code)) return data(code);
      effects.consume(code);
      return data;
    };
    const newline: State = (code) => {
      effects.enter('lineEnding');
      effects.consume(code);
      effects.exit('lineEnding');
      afterWhitespace = true;
      return lineStart;
    };
    const lineStart: State = (code) => {
      if (code === null || code === DOLLAR) return nok(code);
      if (lineEnding(code)) return newline(code);
      effects.enter('mathTextData');
      return data(code);
    };
    const afterClose: State = (code) => {
      if (code === DOLLAR || digit(code)) return nok(code);
      effects.exit('mathTextSequence');
      effects.exit('mathText');
      return ok(code);
    };
    return start;
  },
};

const pandocDollars: Extension = { text: { [DOLLAR]: pandocMathText } };

/**
 * TeX's explicit delimiters, before CommonMark's character escapes. Use the
 * same tokens/handlers as remark-math, so code, links and worker parsing keep
 * their normal Markdown semantics. Never rewrite the Markdown source.
 */
const bracketMathText: Construct = {
  name: 'bracketMathText',
  tokenize(effects, ok, nok) {
    let closing: number;
    const start: State = (code) => {
      effects.enter('mathText');
      effects.enter('mathTextSequence');
      effects.consume(code);
      return opening;
    };
    const opening: State = (code) => {
      if (code !== 40 && code !== 91) return nok(code);
      closing = code === 40 ? 41 : 93;
      effects.consume(code);
      effects.exit('mathTextSequence');
      return between;
    };
    const between: State = (code) => {
      if (code === null) return nok(code);
      if (lineEnding(code)) {
        effects.enter('lineEnding');
        effects.consume(code);
        effects.exit('lineEnding');
        return between;
      }
      if (code === BACKSLASH) {
        return effects.attempt({ tokenize: close, partial: true }, done, data)(code);
      }
      return data(code);
    };
    const data: State = (code) => {
      effects.enter('mathTextData');
      effects.consume(code);
      return code === BACKSLASH ? escaped : inData;
    };
    const inData: State = (code) => {
      if (code === null || code === BACKSLASH || lineEnding(code)) {
        effects.exit('mathTextData');
        return between(code);
      }
      effects.consume(code);
      return inData;
    };
    const escaped: State = (code) => {
      if (code === null || lineEnding(code)) return inData(code);
      effects.consume(code);
      return inData;
    };
    const done: State = (code) => {
      effects.exit('mathText');
      return ok(code);
    };
    const close: Construct['tokenize'] = (effects, ok, nok) => {
      const slash: State = (code) => {
        effects.enter('mathTextSequence');
        effects.consume(code);
        return end;
      };
      const end: State = (code) => {
        if (code !== closing) return nok(code);
        effects.consume(code);
        effects.exit('mathTextSequence');
        return ok;
      };
      return slash;
    };
    return start;
  },
};

/**
 * Standalone `\[`/`\]` fences must be flow constructs: otherwise CommonMark
 * interprets TeX lines starting with `-`, `>` or `#` before inline math runs.
 * Like `$$` fences, an unfinished block ends at EOF or its container boundary.
 * This keeps interruption and full parsing consistent while text streams in.
 */
const bracketMathFlow: Construct = {
  name: 'bracketMathFlow',
  concrete: true,
  tokenize(effects, ok, nok) {
    const prefix = this.events.at(-1);
    const indent =
      prefix?.[1].type === 'linePrefix' ? this.sliceSerialize(prefix[1], true).length : 0;
    const start: State = (code) => {
      effects.enter('mathFlow');
      effects.enter('mathFlowFence');
      effects.consume(code);
      return opening;
    };
    const opening: State = (code) => {
      if (code !== 91) return nok(code);
      effects.consume(code);
      return factorySpace(effects, afterOpening, 'whitespace');
    };
    const afterOpening: State = (code) => {
      if (code !== null && !lineEnding(code)) return nok(code);
      effects.exit('mathFlowFence');
      if (this.interrupt) return ok(code);
      return continuation(code);
    };
    const continuation: State = (code) =>
      effects.attempt(nonLazyMathContinuation, beforeLine, done)(code);
    const beforeLine: State = (code) => {
      if (code === null) return done(code);
      return effects.attempt({ tokenize: closingFence, partial: true }, done, contentStart)(code);
    };
    const contentStart: State = (code) =>
      indent
        ? factorySpace(effects, beforeContent, 'linePrefix', indent + 1)(code)
        : beforeContent(code);
    const beforeContent: State = (code) => {
      if (code === null) return done(code);
      if (lineEnding(code)) return continuation(code);
      effects.enter('mathFlowValue');
      return content(code);
    };
    const content: State = (code) => {
      if (code === null || lineEnding(code)) {
        effects.exit('mathFlowValue');
        return code === null ? done(code) : continuation(code);
      }
      effects.consume(code);
      return content;
    };
    const done: State = (code) => {
      effects.exit('mathFlow');
      return ok(code);
    };
    const closingFence: Construct['tokenize'] = (effects, ok, nok) => {
      const slash: State = (code) => {
        if (code !== BACKSLASH) return nok(code);
        effects.enter('mathFlowFence');
        effects.consume(code);
        return bracket;
      };
      const bracket: State = (code) => {
        if (code !== 93) return nok(code);
        effects.consume(code);
        return factorySpace(effects, afterClosing, 'whitespace');
      };
      const afterClosing: State = (code) => {
        if (code !== null && !lineEnding(code)) return nok(code);
        effects.exit('mathFlowFence');
        return ok(code);
      };
      return factorySpace(effects, slash, 'linePrefix', 4);
    };
    return start;
  },
};

// A flow block may consume newlines only while its surrounding list/quote
// continues. This is the same boundary check used by micromark-extension-math.
const nonLazyMathContinuation: Construct = {
  partial: true,
  tokenize(effects, ok, nok) {
    const start: State = (code) => {
      if (code === null) return ok(code);
      effects.enter('lineEnding');
      effects.consume(code);
      effects.exit('lineEnding');
      return after;
    };
    const after: State = (code) => (this.parser.lazy[this.now().line] ? nok(code) : ok(code));
    return start;
  },
};

/** remark-math with currency-safe dollars and explicit TeX delimiters. */
const remarkMathDelimiters: Plugin<[], Root> = function () {
  remarkMath.call(this, { singleDollarTextMath: false });
  const data = this.data();
  (data.micromarkExtensions ??= []).push(pandocDollars, {
    flow: { [BACKSLASH]: bracketMathFlow },
    text: { [BACKSLASH]: bracketMathText },
  });
  return (tree, file) => {
    const source = String(file);
    visit(tree, 'inlineMath', (node) => {
      const start = node.position?.start.offset;
      const delimiter = start === undefined ? '' : source.slice(start, start + 2);
      if (delimiter === '\\[' || delimiter === '$$') {
        // A phrasing element stays valid even when display math occurs within
        // a paragraph, emphasis or a table cell; MathML controls its layout.
        node.data!.hProperties!.className = ['language-math', 'math-display'];
      }
    });
  };
};

export const mathPlugins = [remarkMathDelimiters];
