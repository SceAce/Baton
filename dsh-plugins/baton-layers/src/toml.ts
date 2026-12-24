/**
 * Small TOML parser for Baton configuration files.
 *
 * Supports comments, dotted/quoted keys, `[section]` and `[[array.table]]`
 * headers, basic/literal/multiline strings, numbers, booleans, arrays and
 * inline tables. This intentionally covers the Baton config / tools.toml
 * surface without pulling in an npm dependency.
 */

type TomlValue = string | number | boolean | TomlValue[] | TomlObject
export interface TomlObject {
  [key: string]: TomlValue
}

class Parser {
  private readonly text: string
  private pos = 0
  private readonly root: TomlObject = {}

  constructor(text: string) {
    this.text = text
  }

  parse(): TomlObject {
    let current = this.root
    while (true) {
      this.skipSpacesAndComments()
      if (this.pos >= this.text.length) break
      if (this.peek() === '\n' || this.peek() === '\r') {
        this.consumeNewline()
        continue
      }
      if (this.peek() === '[') {
        current = this.parseHeader()
        continue
      }
      const path = this.parseKeyPath()
      this.skipInlineSpaces()
      this.expect('=')
      this.skipInlineSpaces()
      const value = this.parseValue()
      this.assign(current, path, value)
      this.skipInlineSpaces()
      if (this.peek() === '#') this.skipComment()
      if (this.pos < this.text.length && this.peek() !== '\n' && this.peek() !== '\r') {
        throw new Error(`TOML 第 ${this.lineNumber()} 行存在多余内容`)
      }
    }
    return this.root
  }

  private lineNumber(): number {
    return this.text.slice(0, this.pos).split('\n').length
  }

  private peek(offset = 0): string {
    return this.text[this.pos + offset] ?? ''
  }

  private expect(ch: string): void {
    if (this.peek() !== ch) {
      throw new Error(`TOML 第 ${this.lineNumber()} 行期望 '${ch}'`)
    }
    this.pos += 1
  }

  private consumeNewline(): void {
    if (this.peek() === '\r') this.pos += 1
    if (this.peek() === '\n') this.pos += 1
  }

  private skipInlineSpaces(): void {
    while (this.peek() === ' ' || this.peek() === '\t') this.pos += 1
  }

  private skipComment(): void {
    while (this.pos < this.text.length && this.peek() !== '\n') this.pos += 1
  }

  private skipSpacesAndComments(): void {
    while (this.pos < this.text.length) {
      const ch = this.peek()
      if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') {
        this.pos += 1
      } else if (ch === '#') {
        this.skipComment()
      } else {
        break
      }
    }
  }

  private skipValueSpaces(): void {
    while (this.pos < this.text.length) {
      const ch = this.peek()
      if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') {
        this.pos += 1
      } else if (ch === '#') {
        this.skipComment()
      } else {
        break
      }
    }
  }

  private parseHeader(): TomlObject {
    this.expect('[')
    let arrayTable = false
    if (this.peek() === '[') {
      arrayTable = true
      this.pos += 1
    }
    this.skipInlineSpaces()
    const path = this.parseKeyPath()
    this.skipInlineSpaces()
    this.expect(']')
    if (arrayTable) this.expect(']')
    if (this.peek() === '#') this.skipComment()
    if (this.peek() === '\r') this.pos += 1
    if (this.peek() === '\n') this.pos += 1
    if (path.length === 0) throw new Error(`TOML 第 ${this.lineNumber()} 行空表名`)

    let node: TomlObject = this.root
    for (let i = 0; i < path.length; i += 1) {
      const key = path[i] as string
      const last = i === path.length - 1
      if (last && arrayTable) {
        const existing = node[key]
        if (existing === undefined) {
          const item: TomlObject = {}
          node[key] = [item]
          return item
        }
        if (!Array.isArray(existing)) {
          throw new Error(`TOML 表 ${path.join('.')} 与已有值冲突`)
        }
        const item: TomlObject = {}
        existing.push(item)
        return item
      }
      const existing = node[key]
      if (existing === undefined) {
        const child: TomlObject = {}
        node[key] = child
        node = child
      } else if (typeof existing === 'object' && existing !== null && !Array.isArray(existing)) {
        node = existing as TomlObject
      } else if (Array.isArray(existing) && existing.length > 0) {
        const lastItem = existing[existing.length - 1]
        if (typeof lastItem === 'object' && lastItem !== null && !Array.isArray(lastItem)) {
          node = lastItem as TomlObject
        } else {
          throw new Error(`TOML 表 ${path.join('.')} 与已有值冲突`)
        }
      } else {
        throw new Error(`TOML 表 ${path.join('.')} 与已有值冲突`)
      }
    }
    return node
  }

  private parseKeyPath(): string[] {
    const parts: string[] = []
    while (true) {
      this.skipInlineSpaces()
      parts.push(this.parseKeySegment())
      this.skipInlineSpaces()
      if (this.peek() === '.') {
        this.pos += 1
        continue
      }
      break
    }
    return parts
  }

  private parseKeySegment(): string {
    const ch = this.peek()
    if (ch === '"') return this.parseBasicString(false)
    if (ch === "'") return this.parseLiteralString(false)
    let out = ''
    while (this.pos < this.text.length) {
      const c = this.peek()
      if (/[A-Za-z0-9_-]/.test(c)) {
        out += c
        this.pos += 1
      } else {
        break
      }
    }
    if (!out) throw new Error(`TOML 第 ${this.lineNumber()} 行缺少键名`)
    return out
  }

  private parseValue(): TomlValue {
    this.skipInlineSpaces()
    const ch = this.peek()
    if (ch === '"' || ch === "'") return this.parseString()
    if (ch === '[') return this.parseArray()
    if (ch === '{') return this.parseInlineTable()
    let raw = ''
    while (this.pos < this.text.length) {
      const c = this.peek()
      if (c === '\n' || c === '\r' || c === '#' || c === ',' || c === '}' || c === ']') break
      raw += c
      this.pos += 1
    }
    raw = raw.trim()
    if (!raw) throw new Error(`TOML 第 ${this.lineNumber()} 行缺少值`)
    if (raw === 'true') return true
    if (raw === 'false') return false
    const cleaned = raw.replace(/_/g, '')
    if (/^[+-]?\d+$/.test(cleaned)) {
      const n = Number(cleaned)
      if (!Number.isSafeInteger(n)) throw new Error(`TOML 第 ${this.lineNumber()} 行整数超出范围`)
      return n
    }
    if (/^[+-]?(?:\d+\.\d*|\.\d+|\d+)(?:[eE][+-]?\d+)?$/.test(cleaned)) {
      return Number(cleaned)
    }
    // Keep dates and other scalar literals as strings.
    if (/^[+-]?(?:inf|nan)$/.test(cleaned)) {
      return cleaned.includes('inf') ? (cleaned.startsWith('-') ? -Infinity : Infinity) : NaN
    }
    throw new Error(`TOML 第 ${this.lineNumber()} 行无法解析值：${raw}`)
  }

  private parseString(): string {
    if (this.text.startsWith('"""', this.pos)) return this.parseBasicString(true)
    if (this.text.startsWith("'''", this.pos)) return this.parseLiteralString(true)
    if (this.peek() === '"') return this.parseBasicString(false)
    return this.parseLiteralString(false)
  }

  private parseBasicString(multiline: boolean): string {
    if (multiline) this.pos += 3
    else this.pos += 1
    if (multiline && (this.peek() === '\r' || this.peek() === '\n')) {
      this.consumeNewline()
    }
    let out = ''
    while (this.pos < this.text.length) {
      const ch = this.peek()
      if (multiline && this.text.startsWith('"""', this.pos)) {
        this.pos += 3
        return out
      }
      if (!multiline && ch === '"') {
        this.pos += 1
        return out
      }
      if (ch === '\\') {
        this.pos += 1
        const esc = this.peek()
        this.pos += 1
        switch (esc) {
          case 'n': out += '\n'; break
          case 'r': out += '\r'; break
          case 't': out += '\t'; break
          case 'b': out += '\b'; break
          case 'f': out += '\f'; break
          case '"': out += '"'; break
          case '\\': out += '\\'; break
          case 'u': {
            const hex = this.text.slice(this.pos, this.pos + 4)
            this.pos += 4
            out += String.fromCodePoint(parseInt(hex, 16))
            break
          }
          case 'U': {
            const hex = this.text.slice(this.pos, this.pos + 8)
            this.pos += 8
            out += String.fromCodePoint(parseInt(hex, 16))
            break
          }
          case '\n':
            if (multiline) {
              this.skipValueSpaces()
            } else {
              throw new Error(`TOML 第 ${this.lineNumber()} 行字符串转义非法`)
            }
            break
          default:
            throw new Error(`TOML 第 ${this.lineNumber()} 行字符串转义非法：\\${esc}`)
        }
        continue
      }
      out += ch
      this.pos += 1
    }
    throw new Error(`TOML 第 ${this.lineNumber()} 行字符串未闭合`)
  }

  private parseLiteralString(multiline: boolean): string {
    if (multiline) this.pos += 3
    else this.pos += 1
    if (multiline && (this.peek() === '\r' || this.peek() === '\n')) {
      this.consumeNewline()
    }
    const closing = multiline ? "'''" : "'"
    const start = this.pos
    while (this.pos < this.text.length) {
      if (this.text.startsWith(closing, this.pos)) {
        const out = this.text.slice(start, this.pos)
        this.pos += closing.length
        return out
      }
      this.pos += 1
    }
    throw new Error(`TOML 第 ${this.lineNumber()} 行字符串未闭合`)
  }

  private parseArray(): TomlValue[] {
    this.expect('[')
    const out: TomlValue[] = []
    while (true) {
      this.skipValueSpaces()
      if (this.peek() === ']') {
        this.pos += 1
        return out
      }
      out.push(this.parseValue())
      this.skipValueSpaces()
      if (this.peek() === ',') {
        this.pos += 1
        continue
      }
      if (this.peek() === ']') {
        this.pos += 1
        return out
      }
      throw new Error(`TOML 第 ${this.lineNumber()} 行数组缺少逗号或右括号`)
    }
  }

  private parseInlineTable(): TomlObject {
    this.expect('{')
    const out: TomlObject = {}
    while (true) {
      this.skipInlineSpaces()
      if (this.peek() === '}') {
        this.pos += 1
        return out
      }
      const path = this.parseKeyPath()
      this.skipInlineSpaces()
      this.expect('=')
      this.skipInlineSpaces()
      const value = this.parseValue()
      this.assign(out, path, value)
      this.skipInlineSpaces()
      if (this.peek() === ',') {
        this.pos += 1
        continue
      }
      if (this.peek() === '}') {
        this.pos += 1
        return out
      }
      throw new Error(`TOML 第 ${this.lineNumber()} 行内联表缺少逗号或右花括号`)
    }
  }

  private assign(target: TomlObject, path: string[], value: TomlValue): void {
    let node = target
    for (let i = 0; i < path.length - 1; i += 1) {
      const key = path[i] as string
      const existing = node[key]
      if (existing === undefined) {
        const child: TomlObject = {}
        node[key] = child
        node = child
      } else if (typeof existing === 'object' && existing !== null && !Array.isArray(existing)) {
        node = existing as TomlObject
      } else {
        throw new Error(`TOML 键 ${path.join('.')} 与已有值冲突`)
      }
    }
    const leaf = path[path.length - 1] as string
    if (Object.hasOwn(node, leaf)) {
      throw new Error(`TOML 键 ${path.join('.')} 重复定义`)
    }
    node[leaf] = value
  }
}

export function parseToml(text: string): TomlObject {
  return new Parser(text).parse()
}

function formatKey(key: string): string {
  return /^[A-Za-z0-9_-]+$/.test(key) ? key : JSON.stringify(key)
}

function formatString(value: string): string {
  let out = '"'
  for (const ch of value) {
    switch (ch) {
      case '\\': out += '\\\\'; break
      case '"': out += '\\"'; break
      case '\b': out += '\\b'; break
      case '\t': out += '\\t'; break
      case '\n': out += '\\n'; break
      case '\f': out += '\\f'; break
      case '\r': out += '\\r'; break
      default: {
        const code = ch.codePointAt(0) ?? 0
        if (code < 0x20 || code === 0x7f) {
          out += `\\u${code.toString(16).padStart(4, '0')}`
        } else {
          out += ch
        }
      }
    }
  }
  return `${out}"`
}

function isTomlObject(value: TomlValue): value is TomlObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function formatInlineValue(value: TomlValue): string {
  if (typeof value === 'string') return formatString(value)
  if (typeof value === 'number') {
    if (Number.isNaN(value)) return 'nan'
    if (value === Infinity) return 'inf'
    if (value === -Infinity) return '-inf'
    return String(value)
  }
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (Array.isArray(value)) {
    return `[${value.map(item => formatInlineValue(item)).join(', ')}]`
  }
  if (isTomlObject(value)) {
    return `{ ${Object.entries(value)
      .filter(([, item]) => item !== undefined)
      .map(([key, item]) => `${formatKey(key)} = ${formatInlineValue(item)}`)
      .join(', ')} }`
  }
  return '""'
}

function emitTable(
  lines: string[],
  path: string[],
  table: TomlObject,
): void {
  if (path.length > 0) lines.push(`[${path.map(formatKey).join('.')}]`)
  const scalars: Array<[string, TomlValue]> = []
  const children: Array<[string, TomlObject]> = []
  for (const [key, value] of Object.entries(table)) {
    if (value === undefined) continue
    if (isTomlObject(value)) children.push([key, value])
    else scalars.push([key, value])
  }
  for (const [key, value] of scalars) {
    lines.push(`${formatKey(key)} = ${formatInlineValue(value)}`)
  }
  if (scalars.length > 0) lines.push('')
  for (const [key, value] of children) {
    emitTable(lines, [...path, key], value)
  }
}

/** Serialize a parsed TOML object back to TOML (comments/formatting are not preserved). */
export function stringifyToml(root: TomlObject): string {
  const lines: string[] = []
  emitTable(lines, [], root)
  while (lines.length > 0 && lines[lines.length - 1] === '') lines.pop()
  return `${lines.join('\n')}\n`
}
