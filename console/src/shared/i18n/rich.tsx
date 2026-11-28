// Messages with markup: "<b>Drain</b> a node before {action}". Tags are
// replaced by the caller's render functions, placeholders by any React node.
// Only these two constructs are understood; text is never parsed as HTML.

import { Fragment, type ReactNode } from 'react'
import { numberFormat, type Locale } from './core'

export type RichValue = ReactNode | ((chunks: ReactNode) => ReactNode)
export type RichValues = Record<string, RichValue>

type Token =
  | { kind: 'text'; text: string }
  | { kind: 'var'; name: string }
  | { kind: 'open' | 'close'; name: string }

function tokenize(template: string): Token[] {
  const tokens: Token[] = []
  const re = /\{(\w+)\}|<(\/?)(\w+)>/g
  let last = 0
  for (let m = re.exec(template); m; m = re.exec(template)) {
    if (m.index > last) tokens.push({ kind: 'text', text: template.slice(last, m.index) })
    if (m[1] !== undefined) tokens.push({ kind: 'var', name: m[1] })
    else tokens.push({ kind: m[2] ? 'close' : 'open', name: m[3] as string })
    last = re.lastIndex
  }
  if (last < template.length) tokens.push({ kind: 'text', text: template.slice(last) })
  return tokens
}

export function formatRich(locale: Locale, template: string, values: RichValues = {}): ReactNode {
  const tokens = tokenize(template)
  let i = 0
  let key = 0

  function render(until: string | null): ReactNode[] {
    const out: ReactNode[] = []
    while (i < tokens.length) {
      const token = tokens[i] as Token
      i += 1
      if (token.kind === 'text') out.push(token.text)
      else if (token.kind === 'var') {
        const value = values[token.name]
        if (typeof value === 'number') out.push(numberFormat(locale).format(value))
        else if (typeof value === 'function') out.push(`{${token.name}}`)
        else
          out.push(
            <Fragment key={`v${key++}`}>
              {value === undefined ? `{${token.name}}` : value}
            </Fragment>,
          )
      } else if (token.kind === 'open') {
        const children = render(token.name)
        const wrap = values[token.name]
        out.push(
          <Fragment key={`t${key++}`}>
            {typeof wrap === 'function' ? wrap(<>{children}</>) : children}
          </Fragment>,
        )
      } else if (token.name === until) {
        return out
      }
    }
    return out
  }

  const nodes = render(null)
  return nodes.length === 1 ? nodes[0] : <>{nodes}</>
}
