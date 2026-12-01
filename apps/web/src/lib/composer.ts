/**
 * Pure parts of a session's input box (Composer): how drafts and transcripts join the text
 * already typed, and what a key press does. Tested in apps/server/test/web-logic2.test.ts.
 */

/** An "ask the agent" draft goes after the text typed so far, as a paragraph of its own. */
export const appendDraft = (prev: string, draft: string) => (prev.trim() ? `${prev.trimEnd()}\n\n${draft}` : draft);

/** A voice transcript continues the text typed so far on the same line. */
export const appendSpoken = (prev: string, spoken: string) => (prev.trim() ? `${prev.trimEnd()} ${spoken}` : spoken);

/** i18n keys of the one-tap replies (each has a `…Text` key with what goes into the input). */
export const QUICK_REPLIES = ['quick.continue', 'quick.changes', 'quick.tests', 'quick.commit'] as const;

/**
 * A key in the input: Escape stops a running turn; Enter sends (Shift+Enter is a new line;
 * on a touch screen Enter is a new line too, Ctrl/⌘+Enter sends); anything else is typing.
 */
export function composerKey(e: Pick<KeyboardEvent, 'key' | 'shiftKey' | 'ctrlKey' | 'metaKey'>, s: { busy: boolean; canStop: boolean; touch: boolean }): 'stop' | 'send' | null {
  if (e.key === 'Escape' && s.busy && s.canStop) return 'stop';
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey || (!e.shiftKey && !s.touch))) return 'send';
  return null;
}
