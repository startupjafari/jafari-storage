import { describe, expect, it } from 'vitest';
import { render } from '@testing-library/react';
import { Snippet, parseSnippet } from './snippet';

describe('parseSnippet', () => {
  it('splits matches marked with brackets', () => {
    expect(parseSnippet('the [quarterly] [budget] plan')).toEqual([
      { text: 'the ', match: false },
      { text: 'quarterly', match: true },
      { text: ' ', match: false },
      { text: 'budget', match: true },
      { text: ' plan', match: false },
    ]);
  });

  it('keeps unbalanced or empty brackets as text', () => {
    expect(parseSnippet('a [b')).toEqual([{ text: 'a [b', match: false }]);
    expect(parseSnippet('x ] y')).toEqual([{ text: 'x ] y', match: false }]);
    expect(parseSnippet('[] z')).toEqual([{ text: '[] z', match: false }]);
    expect(parseSnippet('')).toEqual([]);
  });
});

describe('<Snippet>', () => {
  it('highlights matches with <mark>', () => {
    const { container } = render(<Snippet text="…the [budget] for 2026…" />);
    const marks = container.querySelectorAll('mark');
    expect(marks).toHaveLength(1);
    expect(marks[0]?.textContent).toBe('budget');
    expect(container.textContent).toBe('…the budget for 2026…');
  });

  it('never interprets the snippet as HTML', () => {
    const hostile = '<img src=x onerror="alert(1)"> [<b>bold</b>] <script>alert(2)</script>';
    const { container } = render(<Snippet text={hostile} />);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('b')).toBeNull();
    const mark = container.querySelector('mark');
    expect(mark?.textContent).toBe('<b>bold</b>');
    expect(container.textContent).toContain('<img src=x onerror="alert(1)">');
  });
});
