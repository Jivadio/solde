// SPDX-License-Identifier: AGPL-3.0-or-later
// A pseudo-German catalogue for the design captures. The real `de`
// catalogue is still untranslated (it holds the English text), so it says
// nothing about German text expansion. This one stretches every English
// word of four letters or more by about 40 % with German-looking endings,
// written as one unbreakable word like a German compound, and adds umlauts.
// ICU arguments, plural and select branches and `#` stay valid, so the app
// formats it like any catalogue. It only exists in the capture build.

type Tree = { [key: string]: string | Tree };

const ENDINGS = 'ungsverwaltungseinstellungen';
const UMLAUTS: Record<string, string> = { a: 'ä', o: 'ö', u: 'ü' };
/** Brand names and acronyms read the same in German. */
const KEEP = new Set([
  'Solde',
  'Enable',
  'Banking',
  'IBAN',
  'HTTP',
  'HTTPS',
  'PEM',
  'PIN',
  'API',
  'Docker',
  'Compose',
  'SOLDE',
]);

function stretchWord(word: string): string {
  if (KEEP.has(word)) return word;
  const umlauted = word.replace(/[aou]/, (c) => UMLAUTS[c] ?? c);
  if (word.length < 4) return umlauted;
  return umlauted + ENDINGS.slice(0, Math.ceil(word.length * 0.4));
}

function stretchText(text: string): string {
  // Keep rich-text tags (`<link>`) as they are.
  return text
    .split(/(<[^>]*>)/)
    .map((part) =>
      part.startsWith('<') ? part : part.replace(/[A-Za-z]+/g, stretchWord),
    )
    .join('');
}

/**
 * Stretches the literal text of an ICU message. Literal text sits at an
 * even brace depth: the top level, and the inside of plural or select
 * branches; odd depths hold argument names and keywords.
 */
export function pseudoMessage(message: string): string {
  let out = '';
  let literal = '';
  let depth = 0;
  const flush = () => {
    out += depth % 2 === 0 ? stretchText(literal) : literal;
    literal = '';
  };
  for (const char of message) {
    if (char === '{' || char === '}') {
      flush();
      depth += char === '{' ? 1 : -1;
      out += char;
    } else {
      literal += char;
    }
  }
  flush();
  return out;
}

/** The whole catalogue, stretched, declared as German. */
export function pseudoCatalogue(english: Tree): Tree {
  const walk = (tree: Tree): Tree =>
    Object.fromEntries(
      Object.entries(tree).map(([key, value]) => [
        key,
        typeof value === 'string' ? pseudoMessage(value) : walk(value),
      ]),
    );
  const rest = { ...english };
  delete rest['_meta'];
  return { _meta: { language: 'de', status: 'translated' }, ...walk(rest) };
}
