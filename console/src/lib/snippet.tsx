// Search snippets mark matches with `[` and `]` (SQLite FTS5 `snippet()`).
// They are rendered as React text nodes inside <mark>, never as HTML.

export interface SnippetPart {
  text: string;
  match: boolean;
}

/**
 * Split a snippet into plain and matched parts. A `[` opens a match only if
 * a `]` follows; unbalanced brackets stay literal text.
 */
export function parseSnippet(snippet: string): SnippetPart[] {
  const parts: SnippetPart[] = [];
  const push = (text: string, match: boolean) => {
    if (!text) return;
    const last = parts[parts.length - 1];
    if (last && last.match === match) last.text += text;
    else parts.push({ text, match });
  };
  let i = 0;
  while (i < snippet.length) {
    const open = snippet.indexOf('[', i);
    if (open < 0) {
      push(snippet.slice(i), false);
      break;
    }
    const close = snippet.indexOf(']', open + 1);
    if (close < 0) {
      push(snippet.slice(i), false);
      break;
    }
    push(snippet.slice(i, open), false);
    const inner = snippet.slice(open + 1, close);
    if (inner) push(inner, true);
    else push('[]', false);
    i = close + 1;
  }
  return parts;
}

export function Snippet({ text }: { text: string }) {
  return (
    <span className="snippet">
      {parseSnippet(text).map((part, index) =>
        part.match ? (
          <mark key={index} className="rounded-sm bg-warning/20 px-0.5 font-medium text-foreground">
            {part.text}
          </mark>
        ) : (
          <span key={index}>{part.text}</span>
        ),
      )}
    </span>
  );
}
