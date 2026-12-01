import { RefreshCw } from 'lucide-react';
import { t } from '../i18n';
import { Button } from './ui';

/**
 * The data under a form changed elsewhere (an agent's change to the hub, another tab) while
 * the person was editing: said in words, with a button that takes the new version.
 * `kind`: `list` — a save is held back until then (it would wipe the change); `form` — a save
 * keeps what was typed.
 */
export function StaleNotice({ kind, onReload }: { kind: 'list' | 'form'; onReload: () => void }) {
  return (
    <div role="status" className="flex flex-wrap items-center gap-2 border border-warn/50 bg-warn/10 px-3 py-2 text-sm">
      <span className="min-w-0 flex-1">{kind === 'list' ? t('stale.list') : t('stale.form')}</span>
      <Button size="sm" onClick={onReload}>
        <RefreshCw className="size-3.5" /> {t('stale.reload')}
      </Button>
    </div>
  );
}
