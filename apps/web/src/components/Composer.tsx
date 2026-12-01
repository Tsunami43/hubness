import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { ArrowUp, Loader2, Square } from 'lucide-react';
import { useDraft } from '../lib/ask';
import { AttachButton, PendingFiles, usePendingFiles, type PendingFile } from '../lib/attachments';
import { appendDraft, appendSpoken, composerKey, QUICK_REPLIES } from '../lib/composer';
import { MicButton } from '../lib/voice';
import { t } from '../i18n';
import { ErrorLine, IconButton } from './ui';

const isTouch = () => window.matchMedia('(pointer: coarse)').matches;

/** Once the new text is in the field: put the caret at its end (and focus it, unless `focus` is false). */
const caretToEnd = (ref: RefObject<HTMLTextAreaElement | null>, focus = true) =>
  setTimeout(() => {
    const el = ref.current;
    if (!el) return;
    if (focus) el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, 0);

/**
 * Input box, as in Claude/ChatGPT: a floating card above the feed (with
 * bottom spacing and a gradient), a multiline field, and a bar below: agent and
 * mode (open settings), status, send/stop. Enter sends,
 * Shift+Enter inserts a new line (on phone Enter inserts a new line).
 */
export function Composer({
  onSend,
  onStop,
  busy,
  disabled,
  placeholder,
  toolbar,
  minRows = 2,
  autoFocus,
  draftKey,
  quick,
}: {
  /** Send the text and attached files; true — sent (the input is cleared). */
  onSend: (text: string, files: PendingFile[]) => Promise<boolean>;
  onStop?: () => void;
  busy: boolean;
  disabled?: boolean;
  placeholder: string;
  /** Left side of the bar (agent, mode). */
  toolbar?: ReactNode;
  minRows?: number;
  autoFocus?: boolean;
  /** Drafts key ("ask the agent" about selected code/output). */
  draftKey?: string;
  /** Offer one-tap replies above an empty input (an existing conversation). */
  quick?: boolean;
}) {
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const ref = useRef<HTMLTextAreaElement>(null);
  const att = usePendingFiles();
  const ready = Boolean(text.trim() || att.files.length);

  // the field grows with its text, up to 40% of the screen
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, Math.round((window.visualViewport?.height ?? window.innerHeight) * 0.4))}px`;
  }, [text]);

  useEffect(() => {
    if (autoFocus && !isTouch()) ref.current?.focus();
  }, [autoFocus]);

  useDraft(draftKey, (d) => {
    setText((prev) => appendDraft(prev, d));
    caretToEnd(ref);
  });

  /** A transcript goes after the text already typed; the caret moves to its end. */
  const insertVoice = (spoken: string) => {
    setText((prev) => appendSpoken(prev, spoken));
    caretToEnd(ref, !isTouch());
  };

  const send = async () => {
    if (!ready || sending || busy || disabled) return;
    setSending(true);
    const ok = await onSend(text.trim(), att.files);
    setSending(false);
    if (ok) {
      setText('');
      att.clear();
    }
  };

  // one tap fills the input (still sent by hand): the replies a phone user types most
  const pick = (q: string) => {
    setText(q);
    caretToEnd(ref);
  };

  // TUI (like opencode): a frame with ">", below it a status line: agent, mode, keys
  return (
    <div className="shrink-0 px-2 pb-[max(0.5rem,var(--safe-b))] sm:px-4">
      <div className="mx-auto mb-2 max-w-3xl sm:mb-3">
        {quick && !busy && !text.trim() && !att.files.length ? <QuickReplies onPick={pick} /> : null}
        <div
          {...att.dropProps}
          className={`border bg-surface py-2.5 pr-2.5 pl-4 transition pointer-coarse:pl-5 focus-within:border-accent ${att.dragging ? 'border-accent bg-accent/5' : 'border-line'}`}
        >
          <PendingFiles files={att.files} onRemove={att.remove} />
          <div
            className="flex cursor-text items-start gap-2"
            onClick={(e) => {
              if (e.target === e.currentTarget) ref.current?.focus();
            }}
          >
            <span className="pt-px leading-6 text-accent select-none">&gt;</span>
            <textarea
              ref={ref}
              data-autofocus
              rows={minRows}
              value={text}
              placeholder={att.dragging ? t('attach.drop') : placeholder}
              onPaste={att.onPaste}
              onChange={(e) => setText(e.target.value)}
              onKeyDown={(e) => {
                const k = composerKey(e, { busy, canStop: Boolean(onStop), touch: isTouch() });
                if (!k) return;
                e.preventDefault();
                if (k === 'stop') onStop?.();
                else void send();
              }}
              className="min-w-0 flex-1 resize-none [scrollbar-width:thin] bg-transparent text-[15px] leading-6 outline-none placeholder:text-muted/70 sm:text-[14px]"
            />
            <MicButton onText={insertVoice} onError={att.setError} />
            <AttachButton onPick={att.add} />
            {busy && onStop ? (
              <IconButton label={t('session.stop')} onClick={onStop} className="size-8 border border-danger/60 text-danger hover:bg-danger/10 hover:text-danger">
                <Square className="size-3 fill-current" />
              </IconButton>
            ) : (
              // not an IconButton: its muted text and faded disabled state would wash out the accent fill
              <button
                type="button"
                aria-label={t('session.send')}
                title={t('session.send')}
                onClick={() => void send()}
                disabled={!ready || sending || disabled}
                className={`ui-btn tap inline-flex size-8 shrink-0 items-center justify-center ${ready || sending ? 'btn-accent' : 'border border-line text-muted'}`}
              >
                {sending ? <Loader2 className="size-4 animate-spin" /> : <ArrowUp className="size-4" strokeWidth={2.5} />}
              </button>
            )}
          </div>
        </div>
        <ErrorLine error={att.error} />
        <ComposerStatus toolbar={toolbar} busy={busy} canStop={Boolean(onStop)} />
      </div>
    </div>
  );
}

/** One-tap replies above an empty input. */
function QuickReplies({ onPick }: { onPick: (text: string) => void }) {
  return (
    <div className="mb-1.5 flex gap-1.5 overflow-x-auto [scrollbar-width:none]">
      {QUICK_REPLIES.map((k) => (
        <button
          key={k}
          type="button"
          onClick={() => onPick(t(`${k}Text` as const))}
          className="ui-btn shrink-0 border border-line bg-surface px-2.5 py-1 text-xs text-muted hover:border-accent hover:text-fg pointer-coarse:py-1.5"
        >
          {t(k)}
        </button>
      ))}
    </div>
  );
}

/** The line under the input: agent and mode (`toolbar`), "working…", the keys (not on a touch screen). */
function ComposerStatus({ toolbar, busy, canStop }: { toolbar?: ReactNode; busy: boolean; canStop: boolean }) {
  return (
    <div className="flex min-h-6 items-center gap-3 px-1 pt-1 text-xs text-muted">
      {toolbar}
      {busy ? (
        <span className="inline-flex min-w-0 items-center gap-1.5 text-ok">
          <Loader2 className="size-3 shrink-0 animate-spin" />
          <span className="truncate">{t('session.working')}</span>
        </span>
      ) : null}
      {!isTouch() ? (
        <span className="ml-auto hidden shrink-0 md:inline">
          {busy && canStop ? (
            <>
              <span className="text-fg">esc</span> {t('session.keyStop')}
            </>
          ) : (
            <>
              <span className="text-fg">enter</span> {t('session.keySend')} · <span className="text-fg">shift+enter</span> {t('session.keyNewline')}
            </>
          )}
        </span>
      ) : null}
    </div>
  );
}
