// Вкладка «Логи»: разбор свежего лога/краш-репорта, журнал запусков и отчёт.
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { save } from '@tauri-apps/plugin-dialog';
import { api, type Instance, type LogAnalysis, type LogFinding } from '../lib/api';
import { useT } from '../lib/i18n';
import { curInstance, flushInstance, loadProfileContent, useStore } from '../store';
import { ConflictsPanel } from './ConflictsPanel';

const fmtDate = (unix: number): string => {
  const d = new Date(unix * 1000);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
};

const SEV_LABEL: Record<string, string> = {
  error: 'Ошибка',
  warn: 'Предупреждение',
  info: 'Инфо',
};

export function LogsTab({ inst }: { inst: Instance }) {
  const t = useT();
  const [conflictsFor, showConflicts] = useState<string | null>(null);
  const conflictsHeading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { if (conflictsFor === inst.id) conflictsHeading.current?.focus(); }, [conflictsFor, inst.id]);
  const [data, setData] = useState<LogAnalysis | null>(null);
  const [busy, setBusy] = useState(true);
  const [readError, setReadError] = useState('');
  const [report, setReport] = useState<{ token: string; text: string } | null>(null);
  const fixPending = useRef(false);
  const reportPending = useRef(false);
  const [reportBusy, setReportBusy] = useState(false);
  const [rulesUrl, setRulesUrl] = useState('');
  const [rulesBusy, setRulesBusy] = useState(false);

  const mounted = useRef(false);
  const request = useRef(0);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; request.current++; };
  }, []);
  const current = useCallback(() => mounted.current && curInstance(useStore.getState())?.id === inst.id, [inst.id]);
  const toast = (m: string) => useStore.getState().toastMsg(m);

  const load = useCallback(async () => {
    if (!current()) return;
    const generation = ++request.current;
    setBusy(true);
    setReadError('');
    setData(null);
    try {
      const result = await api.analyzeLogs(inst.id);
      if (current() && generation === request.current) setData(result);
    } catch (e) {
      if (current() && generation === request.current) setReadError(String(e));
    } finally {
      if (current() && generation === request.current) setBusy(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inst.id, current]);

  useEffect(() => {
    void load();
  }, [load]);

  const applyFix = async (f: LogFinding, kind: string, value: string | null) => {
    if (!current() || busy || fixPending.current || !data?.findings.includes(f)) return;
    if (kind === 'open_conflicts') {
      showConflicts(inst.id);
      if (conflictsFor === inst.id) conflictsHeading.current?.focus();
      return;
    }
    if (kind === 'relogin') {
      useStore.getState().set({ view: 'accounts' });
      return;
    }
    if (kind === 'open_memory_settings') {
      useStore.getState().set({ sec: 'j' });
      return;
    }
    if (kind === 'open_loader_settings' || kind === 'reinstall_loader') {
      useStore.getState().set({ sec: 'g' });
      return;
    }
    fixPending.current = true;
    try {
      if (kind === 'increase_ram' || kind === 'reset_java') await flushInstance(inst.id);
      if (!current()) return;
      const before = useStore.getState().instances.find(i => i.id === inst.id);
      const next = await api.logApplyFix(inst.id, kind, value);
      // Merge only the fields changed by this native fix. A late reply must
      // not undo edits already made in another settings view.
      if (next && before && next.id === inst.id) {
        const st = useStore.getState();
        st.set({ instances: st.instances.map(i => {
          if (i.id !== inst.id) return i;
          if (kind === 'increase_ram' && i.ramMaxMb === before.ramMaxMb) return { ...i, ramMaxMb: next.ramMaxMb };
          if (kind === 'reset_java') return { ...i,
            ...(i.javaMajor === before.javaMajor ? { javaMajor: next.javaMajor } : {}),
            ...(i.javaPath === before.javaPath ? { javaPath: next.javaPath } : {}) };
          return i;
        }) });
      }
      if (!current()) return;
      if (kind === 'backup_world' || ['open_configs','open_crash_reports','open_instance'].includes(kind)) return;
      toast(t('Исправление применено: {x}', { x: f.title }));
      await load();
    } catch (e) {
      if (current()) toast(String(e));
    } finally { fixPending.current = false; }
  };

  const runReportOperation = async (operation: () => Promise<void>) => {
    if (!current() || reportPending.current) return;
    reportPending.current = true;
    setReportBusy(true);
    try {
      await operation();
    } catch (e) {
      if (current()) toast(String(e));
    } finally {
      reportPending.current = false;
      if (mounted.current) setReportBusy(false);
    }
  };

  const makeReport = () => runReportOperation(async () => {
    const snapshot = await api.logSupportSnapshot(inst.id);
    if (current()) setReport(snapshot);
  });

  const saveReport = () => runReportOperation(async () => {
    const dest = await save({
      defaultPath: `arbuz-report-${inst.name.replace(/[^\w.-]+/g, '-')}.txt`,
      filters: [{ name: 'Text', extensions: ['txt'] }],
    });
    if (!dest || !current()) return;
    const snapshot = report || await api.logSupportSnapshot(inst.id);
    if (!current()) return;
    if (!report) setReport(snapshot);
    await api.logSaveReport(inst.id, dest, snapshot.token);
    if (current()) toast(t('Отчёт сохранён'));
  });

  const copyReport = () => runReportOperation(async () => {
    const snapshot = report || await api.logSupportSnapshot(inst.id);
    if (!current()) return;
    if (!report) setReport(snapshot);
    await navigator.clipboard.writeText(snapshot.text);
    if (current()) toast(t('Отчёт скопирован'));
  });

  const updateRules = async () => {
    if (!rulesUrl.trim()) return;
    setRulesBusy(true);
    try {
      const n = await api.logUpdateRules(rulesUrl.trim());
      toast(t('Правил загружено: {n}', { n }));
      setRulesUrl('');
      await load();
    } catch (e) {
      if (current()) toast(String(e));
    } finally {
      setRulesBusy(false);
    }
  };

  if (busy && !data) {
    return <div className="hint">{t('Разбираем лог…')}</div>;
  }

  if (readError) return <div className="logs-tab">
    <p role="alert">{readError}</p>
    <button className="btn sm" onClick={() => void load()}>{t('Перепроверить')}</button>
  </div>;
  const findings = data?.findings ?? [];
  const journal = data?.journal ?? [];
  const journalWarnings = data?.journalWarnings ?? [];

  return (
    <div className="logs-tab" style={{ maxWidth: 880 }}>
      <div className="logs-head">
        <b>{t('Анализатор логов')}</b>
        <span className="hint">
          {data?.found
            ? t('Файл: {f}', { f: data.file ?? '' })
            : t('Свежий лог или краш-репорт не найден')}
        </span>
        <button className="btn sm" disabled={busy} onClick={() => void load()}>
          {busy ? t('Проверяем…') : t('Перепроверить')}
        </button>
      </div>

      {findings.length === 0 ? (
        data?.found ? <div className="logs-ok">✓ {t('Проблем в логе не найдено.')}</div> : null
      ) : (
        <div className="logs-findings">
          {findings.map((f) => (
            <div className={'log-row ' + (f.severity === 'error' ? 'err' : 'warn')} key={f.id}>
              <div className="log-main">
                <div className="log-title">
                  <span className={'log-tag ' + f.severity}>{t(SEV_LABEL[f.severity] ?? f.severity)}</span>
                  <b>{t(f.title)}</b>
                </div>
                <div className="hint">{t(f.detail)}</div>
              </div>
              <div className="log-actions">
                {f.fixes.filter(fx => fx.kind !== 'update_driver' && fx.kind !== 'check_network').map((fx) => (
                  <button
                    key={fx.kind + fx.label}
                    disabled={busy}
                    className="btn sm"
                    onClick={() => void applyFix(f, fx.kind, fx.value)}
                  >
                    {fx.kind === 'relogin' ? t('Аккаунты') : t(fx.label)}
                  </button>
                ))}
              </div>
            </div>
          ))}
        </div>
      )}

      {conflictsFor === inst.id && <section>
        <h3 ref={conflictsHeading} tabIndex={-1}>{t('Конфликты модов')}</h3>
        <button className="btn sm" onClick={() => showConflicts(null)}>{t('Закрыть')}</button>
        <ConflictsPanel key={inst.id} inst={inst} revision={data} onApplied={() => loadProfileContent(inst.id)} />
      </section>}
      <div className="logs-head" style={{ marginTop: 18 }}>
        <b>{t('Журнал запусков')}</b>
        <span className="hint">{t('Последние {n}', { n: journal.length })}</span>
      </div>
      {journalWarnings.length > 0 && <div className="panel" role="alert">
        <b>{t('Часть журнала запусков недоступна')}</b>
        <ul>{journalWarnings.map((warning, index) => <li key={index}>{warning}</li>)}</ul>
      </div>}
      {journal.length === 0 && journalWarnings.length === 0 && (
        <div className="hint">{t('Пока нет записей: запустите игру.')}</div>
      )}
      {journal.length > 0 && (
        <table className="logs-journal">
          <thead>
            <tr>
              <th>{t('Начало')}</th>
              <th>{t('Конец')}</th>
              <th>{t('Код выхода')}</th>
              <th>{t('Лог')}</th>
            </tr>
          </thead>
          <tbody>
            {journal.map((r, i) => (
              <tr key={`${r.started}-${i}`}>
                <td>{fmtDate(r.started)}</td>
                <td>{fmtDate(r.ended)}</td>
                <td className={r.exitCode === 0 ? 'ok' : 'bad'}>{r.exitCode ?? '—'}</td>
                <td className="hint" title={r.log ?? ''}>
                  {(r.log ?? '—').split(/[\\/]/).pop()}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      <div className="logs-head" style={{ marginTop: 18 }}>
        <b>{t('Отчёт для поддержки')}</b>
        <span className="hint">{t('Секреты и пути обезличиваются.')}</span>
        <button className="btn sm" disabled={reportBusy} onClick={() => void makeReport()}>
          {t('Собрать')}
        </button>
        <button className="btn sm" disabled={reportBusy} onClick={() => void copyReport()}>
          {t('Копировать')}
        </button>
        <button className="btn sm" disabled={reportBusy} onClick={() => void saveReport()}>
          {t('Сохранить')}
        </button>
      </div>
      {report && <textarea className="logs-report" readOnly value={report.text} spellCheck={false} />}

      <div className="logs-head" style={{ marginTop: 18 }}>
        <b>{t('Обновление правил')}</b>
        <span className="hint">{t('HTTPS-ссылка на JSON с правилами.')}</span>
      </div>
      <div className="row g8">
        <input
          type="text"
          style={{ flex: 1 }}
          placeholder="https://example.com/log-rules.json"
          value={rulesUrl}
          onChange={(e) => setRulesUrl(e.target.value)}
        />
        <button className="btn sm" disabled={rulesBusy || !rulesUrl.trim()} onClick={() => void updateRules()}>
          {rulesBusy ? t('Загрузка…') : t('Обновить')}
        </button>
      </div>
    </div>
  );
}
