import { describe, expect, it } from 'vitest'
import {
  decodeCodexFollowupPrompt,
  normalizeCodexDirectivesForMarkdown,
  normalizeCodexFilePath,
} from './codexMarkdownDirectives'

describe('codexMarkdownDirectives', () => {
  it('limits generated and decoded follow-up prompts to 4000 characters', () => {
    const allowed = 'a'.repeat(4000)
    const tooLong = `${allowed}b`
    const prefix = 'https://kivio.local/__kivio-followup?prompt='
    expect(decodeCodexFollowupPrompt(prefix + allowed)).toEqual(allowed)
    expect(decodeCodexFollowupPrompt(prefix + tooLong)).toBeNull()
    expect(normalizeCodexDirectivesForMarkdown(`:codex-followup[Use]{prompt="${tooLong}"}`)).not.toContain(prefix)
  })

  it('normalizes sandbox:/, sandbox://, and file:// paths', () => {
    expect(normalizeCodexFilePath('sandbox:/Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
    expect(normalizeCodexFilePath('sandbox://Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
    expect(normalizeCodexFilePath('file:///Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
  })

  it('rewrites file citations, follow-up chips (with braces/brackets), and artifact-template containers outside code', () => {
    const input = [
      'Check :codex-file-citation{path="sandbox:/repo/src/routes/{id}/main.ts?raw=1#top" line_range_start=12 line_range_end=18} for details.',
      ':codex-followup[Fix arr[0] handling]{prompt="Fix foo({ a: 1 })"}',
      ':::artifact-template{title="Release Summary"}',
      'Body line',
      ':::',
      'Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.',
      '```md',
      ':codex-followup[Inside fence]{prompt="stay"}',
      '```',
    ].join('\n')

    const output = normalizeCodexDirectivesForMarkdown(input)
    expect(output).toContain('[main.ts:12-18](https://kivio.local/__kivio-file?target=%2Frepo%2Fsrc%2Froutes%2F%7Bid%7D%2Fmain.ts%23L12)')
    expect(output).toContain('[Fix arr\\[0\\] handling](https://kivio.local/__kivio-followup?prompt=Fix%20foo(%7B%20a%3A%201%20%7D))')
    expect(output).toContain('**Release Summary**\nBody line\n')
    expect(output).not.toContain(':::')
    expect(output).toContain('Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.')
    expect(output).toContain(':codex-followup[Inside fence]{prompt="stay"}')
    expect(decodeCodexFollowupPrompt('https://kivio.local/__kivio-followup?prompt=Fix%20foo(%7B%20a%3A%201%20%7D)')).toBe('Fix foo({ a: 1 })')
  })

  it('handles Windows/percent-encoded sandbox URIs, single-slash file URIs, non-positive lines, nested links, and Codex artifact-template display_name/artifact_kind', () => {
    expect(normalizeCodexFilePath('sandbox:C:/Users/me/My%20File.ts')).toBe('C:/Users/me/My File.ts')
    expect(normalizeCodexFilePath('sandbox:C:%5CUsers%5Cme%5Capp.ts')).toBe('C:\\Users\\me\\app.ts')
    expect(normalizeCodexFilePath('file:/Users/me/My%20Doc.md')).toBe('/Users/me/My Doc.md')

    const input = [
      ':codex-file-citation{path="sandbox:/repo/My%20File%231.ts?raw=1" line_range_start=0}',
      '[See :codex-file-citation{path="/repo/inner.ts"}](https://example.com)',
      '::codex-file-citation{path="/repo/literal.ts"}',
      '::artifact-template{artifact_kind="presentation" display_name="Q3 Deck" skill_directory="/skills/deck" skill_name="artifact-template-q3"}',
    ].join('\n')

    const output = normalizeCodexDirectivesForMarkdown(input)
    expect(output).toContain('[My File#1.ts](https://kivio.local/__kivio-file?target=%2Frepo%2FMy%20File%231.ts)')
    expect(output).toContain('[See :codex-file-citation{path="/repo/inner.ts"}](https://example.com)')
    expect(output).toContain('::codex-file-citation{path="/repo/literal.ts"}')
    expect(output).toContain('**Q3 Deck** (Presentation template)')
  })
})
